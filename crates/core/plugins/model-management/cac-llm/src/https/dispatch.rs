//! 兼容已有 Agent Loop 的模型适配器接口，调用统一的 Codec + Transport。

use super::{HttpsModelProvider, ResponseFormat};
use crate::hooks::{self, TerminalOutcome, filter_chunk};
use crate::reasoning_policy::AgentPreference;
use crate::transport::{HttpTransport, attempt_timers, model_request};
use agent_model_inference_support::RequestBodyDebug;
use agent_model_inference_support::observation::{HttpAttemptStage, ModelHttpAttempt, Truncation};
use cac_llm_contracts::ModelRequestView;
use cac_llm_contracts::request_log::{AttemptEvent, observe_attempt};
use core_contracts::{
    CallContext, CancellationToken, ErrorCategory, KernelMessage, KernelModelRequest, ModelAction,
    ModelAdapter, ModelChunk, ModelChunkStream, ModelContentBlock, ModelFailure, ModelRef,
    ModelReply as KernelModelReply, ModelStreamHeader, ModelUsage, TextToolFeedback,
};
use futures_util::{StreamExt, stream};
use model_access_contracts::inference::{
    AdapterCall, AdapterMessage, BlockHeader, CallFailure, CallMetadata, CallPurpose, Chunk,
    ContentBlock, DecodeContext, EffortValue, EncodeContext, EncodedRequest, Endpoint,
    FirstFrameClass, HttpMethod, MessageContent, ModelReply, ProtocolCodec, Role, SendFailure,
    SystemBlock, ThinkingConfig, TransportPreference,
};
use model_providers_contracts::model_defaults::RequestOverrides;
use serde_json::json;
use std::{
    sync::{Arc, Mutex, atomic::AtomicBool},
    time::Instant,
};
use tool_execution_contracts::services::text_tool_name as tool_name;

impl HttpsModelProvider {
    /// 将内核消息和本轮允许的固定工具转换成编解码器可消费的请求。
    pub(super) fn encode_call(
        &self,
        codec: &dyn ProtocolCodec,
        request: &KernelModelRequest<'_>,
        context: &CallContext,
        format: ResponseFormat,
    ) -> Result<EncodedRequest, CallFailure> {
        let mut call = AdapterCall {
            messages: Vec::new(),
            system: Vec::new(),
            tools: Vec::new(),
            metadata: CallMetadata::default(),
            purpose: CallPurpose::Primary,
            budget: None,
            task_budget: None,
            signal: context.cancellation_token.clone(),
        };
        call.metadata.session_id = context.session_id.as_ref().map(|id| id.as_str().to_owned());
        for message in request.messages {
            match message {
                KernelMessage::System(text) => {
                    // Gate A has a leading system field, so preserve ordering or fail.
                    if !call.messages.is_empty() {
                        return Err(ErrorCategory::Validation.into());
                    }
                    call.system.push(SystemBlock {
                        text: text.clone(),
                        cache_control: None,
                    });
                }
                KernelMessage::User(text) | KernelMessage::RetrievedContext(text) => {
                    call.messages.push(AdapterMessage {
                        role: Role::User,
                        content: MessageContent::Text(text.clone()),
                    });
                }
                KernelMessage::Assistant(text) => call.messages.push(AdapterMessage {
                    role: Role::Assistant,
                    content: MessageContent::Text(text.clone()),
                }),
                KernelMessage::ToolCall(tool) => call.messages.push(AdapterMessage {
                    role: Role::Assistant,
                    content: MessageContent::Blocks(vec![ContentBlock::ToolUse {
                        id: tool.call_id.clone(),
                        name: tool_name(tool.operation).to_owned(),
                        input: json!({ "text": tool.text }),
                        caller: None,
                        cache_control: None,
                    }]),
                }),
                KernelMessage::ToolResult { call_id, feedback } => {
                    let (text, is_error) = match feedback {
                        TextToolFeedback::Completed(text) => (text.clone(), false),
                        TextToolFeedback::Denied => ("Tool request denied.".to_owned(), true),
                    };
                    call.messages.push(AdapterMessage {
                        role: Role::User,
                        content: MessageContent::Blocks(vec![ContentBlock::ToolResult {
                            tool_use_id: call_id.clone(),
                            content: Some(MessageContent::Text(text)),
                            is_error: Some(is_error),
                            cache_control: None,
                        }]),
                    });
                }
            }
        }
        // The kernel compatibility request has no declared tools.
        if self.codec.builtin == Some(super::HttpsModelProtocol::OpenAiChat)
            && request.messages.iter().any(|message| {
                matches!(
                    message,
                    KernelMessage::ToolCall(_) | KernelMessage::ToolResult { .. }
                )
            })
        {
            return Err(ErrorCategory::Validation.into());
        }
        self.encode_adapter_call(codec, &call, request.remaining_tokens, format, context)
    }

    fn encode_adapter_call(
        &self,
        codec: &dyn ProtocolCodec,
        call: &AdapterCall,
        budget: u64,
        format: ResponseFormat,
        scope: &CallContext,
    ) -> Result<EncodedRequest, CallFailure> {
        let context = self.encode_context(budget, format)?;
        if let Some(agent) = AgentPreference::current()
            && agent.model.model_id == self.model
        {
            agent.encoded(&context.controls);
        }
        let mut encoded = if self.codec.builtin == Some(super::HttpsModelProtocol::OpenAiChat) {
            let thinking = self.chat_thinking(&context)?;
            if let Some(history) = &self.history
                && call.purpose == CallPurpose::Primary
                && !call.tools.is_empty()
            {
                agent_codec_openai_chat::OpenAiChatCodec::encode_with_history(
                    call,
                    &context,
                    thinking,
                    |text| history.contains(scope, text),
                )
            } else {
                agent_codec_openai_chat::OpenAiChatCodec::encode_with_thinking(
                    call, &context, thinking,
                )
            }
        } else {
            codec.encode(call, &context)
        }?;
        if let Some(options) = &self.extensions {
            super::extensions::apply(&mut encoded.body, options, scope)?;
        }
        Ok(encoded)
    }

    /// 合并模型控制项与本轮输出预算，确定上游返回 SSE 或 JSON。
    fn encode_context(
        &self,
        budget: u64,
        format: ResponseFormat,
    ) -> Result<EncodeContext, ModelFailure> {
        let wire = self.wire_controls(budget)?;
        let max_output_tokens = wire
            .output_tokens
            .map(u32::try_from)
            .transpose()
            .map_err(|_| ErrorCategory::Validation)?;
        let mut controls = RequestOverrides::current().controls;
        controls.temperature = wire.temperature;
        controls.top_p = wire.top_p;
        controls.stop = wire.stop;
        controls.max_output_tokens_override = max_output_tokens.filter(|_| wire.modern_chat_budget);
        controls.thinking = wire.enable_thinking.map(|enabled| {
            if enabled {
                ThinkingConfig::Adaptive
            } else {
                ThinkingConfig::Disabled
            }
        });
        controls.effort_value = wire.reasoning_effort.map(EffortValue);
        controls.transport = Some(match controls.transport {
            Some(TransportPreference::Stream) if self.codec.builtin.is_some() => {
                TransportPreference::Stream
            }
            Some(TransportPreference::NonStream) if self.codec.builtin.is_some() => {
                TransportPreference::NonStream
            }
            _ => match format {
                ResponseFormat::Json => TransportPreference::NonStream,
                ResponseFormat::EventStream => TransportPreference::Stream,
            },
        });
        Ok(EncodeContext {
            model: self.model.clone(),
            capabilities: Arc::new(self.model_capabilities()),
            controls,
            max_output_tokens,
        })
    }

    /// 预先校验编码和 HTTP 请求构造，校验阶段不发送请求。
    pub(super) fn preflight_call(
        &self,
        codec: &dyn ProtocolCodec,
        request: &KernelModelRequest<'_>,
        context: &CallContext,
        format: ResponseFormat,
    ) -> Result<(), ErrorCategory> {
        let encoded = self
            .encode_call(codec, request, context, format)
            .map_err(|failure| failure.category)?;
        model_request(
            self.base.as_ref(),
            &self.endpoint,
            &self.bearer,
            &self.request_options,
            encoded,
        )
        .map(|_| ())
    }

    /// 在首次消费时执行内核请求，并按顺序交付兼容分片和调用终态。
    pub(super) fn stream_call<'a>(
        &'a self,
        codec: Arc<dyn ProtocolCodec>,
        request: KernelModelRequest<'a>,
        context: CallContext,
        format: ResponseFormat,
    ) -> ModelChunkStream<'a> {
        let source = AttemptSource::Kernel {
            messages: request.messages.to_vec(),
            remaining_tokens: request.remaining_tokens,
            remaining_cost_micros: request.remaining_cost_micros,
            format,
        };
        let (chunks, status) = hooked_stream(self.clone(), codec, source, context);
        Box::pin(map_kernel_chunks(
            chunks,
            status,
            self.codec.builtin.is_some(),
        )) as ModelChunkStream<'a>
    }
    /// 发送结构化模型请求并交付正文、思考及工具参数增量。无工具声明时拒绝上游工具调用。
    pub(super) fn structured_stream(
        &self,
        mut call: AdapterCall,
        context: CallContext,
        remaining_tokens: u64,
    ) -> model_access_contracts::inference::ChunkStream {
        if let Some(session) = &context.session_id {
            call.metadata.session_id = Some(session.as_str().to_owned());
        }
        let codec: Arc<dyn ProtocolCodec> =
            if self.codec.builtin == Some(super::HttpsModelProtocol::OpenAiResponses) {
                Arc::new(
                    agent_codec_openai_responses::OpenAiResponsesCodec::for_call(
                        self.codec.codec.profile().clone(),
                        &call,
                    ),
                )
            } else if self.codec.builtin == Some(super::HttpsModelProtocol::OpenAiChat)
                && self.defaults.reasoning_tags == Some(true)
            {
                Arc::new(
                    agent_codec_openai_chat::OpenAiChatCodec::new(
                        self.codec.codec.profile().clone(),
                        self.usage_mode,
                    )
                    .with_reasoning_tags(),
                )
            } else {
                self.codec.codec.clone()
            };
        let source = AttemptSource::Structured {
            allow_tool_chunks: !call.tools.is_empty(),
            call,
            remaining_tokens,
        };
        let mut provider = self.clone();
        if provider.history.is_some()
            && !self.defaults.replay_reasoning.unwrap_or_else(|| {
                self.extensions
                    .as_ref()
                    .is_none_or(|options| options.allow_environment)
                    && super::reasoning_history::enabled(&self.model, || {
                        self.hook_bus()
                            .map_or(serde_json::Value::Null, |bus| bus.reasoning_models())
                    })
            })
        {
            provider.history = None;
        }
        hooked_stream(provider, codec, source, context).0
    }

    /// 为本次 HTTP 出站绑定凭据、计时和取消令牌，返回上游帧及解码上下文。
    async fn open_frames(
        &self,
        codec: &dyn ProtocolCodec,
        encoded: EncodedRequest,
        context: CallContext,
        debug: RequestBodyDebug,
        attempt: u32,
        signal: &CancellationToken,
        agent: Option<&AgentPreference>,
    ) -> Result<
        (
            model_access_contracts::inference::FrameStream,
            DecodeContext,
            Option<u16>,
            ModelHttpAttempt,
        ),
        (ModelFailure, bool),
    > {
        let streaming = encoded.streaming;
        let active = {
            let codec = Arc::downgrade(&self.codec);
            let codecs = self.codecs.clone();
            let profile = self.profile.clone();
            Arc::new(move || {
                codecs.as_ref().is_none_or(|registry| {
                    registry
                        .resolve(&profile)
                        .is_some_and(|current| codec.ptr_eq(&Arc::downgrade(&current)))
                })
            })
        };
        let transport = Arc::new(HttpTransport {
            debug,
            client: self.client.clone(),
            base: self.base.clone(),
            endpoint: self.endpoint.clone(),
            bearer: self.bearer.clone(),
            request_options: self.request_options.clone(),
            context: context.clone(),
            active,
            require_current_route: self.codec.builtin.is_none(),
            has_model_content: self.codec.has_model_content,
            sent: AtomicBool::new(false),
            json_fallback: AtomicBool::new(false),
        });
        let timers = attempt_timers(
            context.deadline.saturating_duration_since(Instant::now()),
            encoded.streaming,
            crate::env_access::timeouts(encoded.streaming),
        );
        let signal = signal.clone();
        let (mut frames, observation) = transport
            .send_frames(encoded, &timers, &signal)
            .await
            .map_err(|error| {
                let rejected = matches!((&error, agent), (SendFailure::Raw(raw), Some(agent))
                    if self.rejected_preference(agent,raw));
                (map_send_failure(codec, error), rejected)
            })?;
        let status = frames.status_code;
        if let Some(first) = frames.frames.next().await {
            match first {
                Ok(frame) => {
                    if let FirstFrameClass::Failure(failure) = codec.classify_first_frame(&frame) {
                        let failure = preserve_status(failure.terminal, status);
                        observation.fail(HttpAttemptStage::Response, failure.category);
                        return Err((failure, false));
                    }
                    frames.frames =
                        Box::pin(stream::once(async { Ok(frame) }).chain(frames.frames));
                }
                Err(raw) => {
                    let failure = preserve_status(codec.normalize_error(raw).terminal, status);
                    observation.fail(HttpAttemptStage::Response, failure.category);
                    return Err((failure, false));
                }
            }
        }
        let streaming = if transport
            .json_fallback
            .load(std::sync::atomic::Ordering::Acquire)
        {
            crate::model_events::report_streaming_fallback();
            false
        } else {
            streaming
        };
        let decode = DecodeContext {
            streaming,
            capabilities: Arc::new(self.model_capabilities()),
            header: BlockHeader {
                attempt_id: attempt,
                message_id: None,
                model_request_id: None,
                generation: None,
                resolved_model_id: self.model.clone(),
                resolved_model_name: None,
                logical_model_id: None,
                logical_model_name: None,
            },
            signal,
            transport,
        };
        Ok((frames, decode, status, observation))
    }
}

/// 单次钩子允许的最大重试次数；超过后终态决定只改写、不再重发。
const MAX_HOOK_RETRIES: u32 = 2;

/// 一次模型分发的来源载荷。
#[allow(clippy::large_enum_variant)]
enum AttemptSource {
    Structured {
        allow_tool_chunks: bool,
        call: AdapterCall,
        remaining_tokens: u64,
    },
    Kernel {
        messages: Vec<KernelMessage>,
        remaining_tokens: u64,
        remaining_cost_micros: u64,
        format: ResponseFormat,
    },
}

/// 统一的结构化与内核流：分片改写、终态决策和请求体重试都在这里完成。
fn hooked_stream(
    provider: HttpsModelProvider,
    codec: Arc<dyn ProtocolCodec>,
    source: AttemptSource,
    context: CallContext,
) -> (
    model_access_contracts::inference::ChunkStream,
    Arc<Mutex<Option<u16>>>,
) {
    let status = Arc::new(Mutex::new(None));
    let status_slot = status.clone();
    let budget = agent_model_inference_support::RetryBudget::current();
    (
        Box::pin(async_stream::stream! {
            let bus = provider.hook_bus();
            let signal = CancellationToken::new();
            let model = ModelRef {
                provider_id: None,
                model_id: provider.model.clone(),
            };
            let purpose = match &source {
                AttemptSource::Structured { call, .. } => call.purpose,
                AttemptSource::Kernel { .. } => CallPurpose::Primary,
            };
            let mut attempt = 1_u32;
            let mut pending_request: Option<ModelRequestView> = None;
            let mut pending_call: Option<AdapterCall> = None;
            let agent = AgentPreference::matching(&context, &provider.model)
                .filter(|_| provider.codec.builtin.is_some());
            loop {
                agent_model_inference_support::observation::reset_attempt_diagnostics();
                let (attempt_provider, overrides) = match agent.as_deref() {
                    Some(agent) => {
                        let (selected, controls) = provider.agent_attempt(agent);
                        (selected, Some(controls))
                    }
                    None => (std::borrow::Cow::Borrowed(&provider), None),
                };
                // Hook retries and effort fallback share the same attempt boundary.
                if attempt > 1 {
                    observe_attempt(AttemptEvent::Start);
                }
                let physical_attempt = budget.as_ref().map_or(attempt, |b| b.attempt());
                let can_repeat = budget.as_ref().is_none_or(|b| b.remaining() > 0);
                // 每次物理发送独立收集等待提示，避免参数回退前的响应污染下一次重试。
                let mut attempt_context = context.clone();
                let retry_after = attempt_context.capture_model_retry_after();
                let attempt_stream = run_attempt(
                    &attempt_provider,
                    codec.clone(),
                    &source,
                    &attempt_context,
                    bus.clone(),
                    &model,
                    purpose,
                    attempt,
                    can_repeat,
                    budget.is_some() && physical_attempt > 1,
                    &signal,
                    pending_request.take(),
                    pending_call.take(),
                    status_slot.clone(),
                );
                let future = agent_model_inference_support::with_provider_mapper(
                    provider.error_mapper.clone(), attempt_stream,
                );
                let (mut chunks, retry) = match overrides {
                    Some(overrides) => overrides.scope(future).await,
                    None => future.await,
                };
                let mut visible = false;
                while let Some(mut chunk) = agent_model_inference_support::with_provider_mapper(
                    provider.error_mapper.clone(), chunks.next(),
                ).await {
                    // 外层重新开流时局部 attempt 从 1 开始，消费方按物理尝试号清空未完成的增量。
                    if let Chunk::Start(header) = &mut chunk {
                        header.attempt_id = physical_attempt;
                    }
                    if let Some(history) = &provider.history
                        && matches!(&source, AttemptSource::Structured { call, .. } if call.purpose == CallPurpose::Primary)
                        && let Chunk::Finish(Ok(reply)) = &chunk
                    {
                        history.record(&context, &reply.content);
                    }
                    if let Chunk::Finish(Err(failure)) = &mut chunk {
                        if let Some(wait) = retry_after.get() {
                            context.report_model_retry_after(*wait);
                        }
                        let mut diagnostics = failure.diagnostics().copied().unwrap_or_default();
                        diagnostics.attempt = std::num::NonZeroU32::new(physical_attempt);
                        failure.set_diagnostics(diagnostics);
                    }
                    if !visible && !matches!(chunk, Chunk::Start(_) | Chunk::Finish(_)) {
                        if let Some(agent) = &agent { agent.mark_visible(); }
                        if let Some(budget) = &budget { budget.mark_visible(); }
                        visible = true;
                    }
                    yield chunk;
                }
                let next = retry
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .take();
                match next {
                    Some(AttemptRetry { request, call }) => {
                        if let Some(budget) = &budget
                            && (!context.model_route_still_current() || !budget.take_retry()) {
                            yield Chunk::Finish(Err(ErrorCategory::Unavailable.into()));
                            return;
                        }
                        pending_request = request;
                        pending_call = call;
                        attempt += 1;
                        continue;
                    }
                    None => return,
                }
            }
        }),
        status,
    )
}

struct AttemptRetry {
    // 两者均为空表示按原始输入和恢复后的控制项重新编码，不复用被拒绝的请求体。
    request: Option<ModelRequestView>,
    call: Option<AdapterCall>,
}

#[allow(clippy::too_many_arguments)]
async fn run_attempt(
    provider: &HttpsModelProvider,
    codec: Arc<dyn ProtocolCodec>,
    source: &AttemptSource,
    context: &CallContext,
    bus: Option<Arc<hooks::ModelHookBus>>,
    model: &ModelRef,
    purpose: CallPurpose,
    attempt: u32,
    can_repeat: bool,
    replay: bool,
    signal: &CancellationToken,
    pending_request: Option<ModelRequestView>,
    pending_call: Option<AdapterCall>,
    status_slot: Arc<Mutex<Option<u16>>>,
) -> (
    model_access_contracts::inference::ChunkStream,
    Arc<Mutex<Option<AttemptRetry>>>,
) {
    let signal = signal.clone();
    let model = model.clone();
    let retry: Arc<Mutex<Option<AttemptRetry>>> = Arc::new(Mutex::new(None));
    let opened = match open_attempt(
        provider,
        codec.as_ref(),
        source,
        context,
        bus.as_deref(),
        &model,
        purpose,
        attempt,
        can_repeat,
        replay,
        &signal,
        pending_request,
        pending_call,
    )
    .await
    {
        Ok(opened) => opened,
        Err(AttemptAction::Finish(failure)) => return (finish_stream(failure), retry),
        Err(AttemptAction::Fallback) => {
            *retry.lock().unwrap() = Some(AttemptRetry {
                request: None,
                call: None,
            });
            return (empty_stream(), retry);
        }
        Err(AttemptAction::Retry { request, call }) => {
            *retry
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(AttemptRetry {
                request: Some(request),
                call,
            });
            return (empty_stream(), retry);
        }
    };
    *status_slot
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = opened.status;
    let OpenedAttempt {
        frames,
        decode,
        status,
        observation,
        view,
        call,
    } = opened;
    let agent_id = call
        .as_ref()
        .and_then(|call| call.metadata.agent_id.clone());
    // Kernel and raw retry attempts have no structured call on the hook bus.
    let session_id = context
        .session_id
        .as_ref()
        .map(|id| id.as_str().to_owned())
        .or_else(|| {
            call.as_ref()
                .and_then(|call| call.metadata.session_id.clone())
        });
    let (chunks, terminal) = decode_attempt(
        codec.clone(),
        frames,
        decode,
        bus.clone(),
        model.clone(),
        attempt,
        agent_id,
        session_id,
        signal.clone(),
        status,
        allows_tool_chunks(source),
    );
    let slot = retry.clone();
    let stream: model_access_contracts::inference::ChunkStream = Box::pin(async_stream::stream! {
        let mut chunks = chunks;
        while let Some(chunk) = chunks.next().await {
            yield chunk;
        }
        let (result, usage) = terminal
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take()
            .unwrap_or_else(|| (Err(truncated_call_failure()), None));
        // Settle the physical attempt before terminal hooks can request a replay.
        match &result {
            Ok(_) => observation.finish(),
            Err(failure) => observation.fail(HttpAttemptStage::Response, failure.category),
        }
        match settle_attempt(
            bus.as_deref(),
            &model,
            purpose,
            attempt,
            can_repeat,
            &view,
            call.as_ref(),
            &signal,
            result,
            status,
            usage,
        )
        .await
        {
            AttemptOutcome::Finish(result) => yield Chunk::Finish(result),
            AttemptOutcome::Retry { request, call } => {
                *slot
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner()) =
                    Some(AttemptRetry { request: Some(request), call });
            }
        }
    });
    (stream, retry)
}

fn finish_stream(failure: CallFailure) -> model_access_contracts::inference::ChunkStream {
    Box::pin(stream::once(async move { Chunk::Finish(Err(failure)) }))
}

fn empty_stream() -> model_access_contracts::inference::ChunkStream {
    Box::pin(stream::empty())
}

struct OpenedAttempt {
    frames: model_access_contracts::inference::FrameStream,
    decode: DecodeContext,
    status: Option<u16>,
    observation: ModelHttpAttempt,
    view: ModelRequestView,
    call: Option<AdapterCall>,
}

enum AttemptAction {
    Fallback,
    Retry {
        request: ModelRequestView,
        call: Option<AdapterCall>,
    },
    Finish(CallFailure),
}

#[allow(clippy::large_enum_variant)]
enum AttemptOutcome {
    Finish(Result<ModelReply, CallFailure>),
    Retry {
        request: ModelRequestView,
        call: Option<AdapterCall>,
    },
}

#[allow(clippy::too_many_arguments)]
#[allow(clippy::result_large_err)]
async fn open_attempt(
    provider: &HttpsModelProvider,
    codec: &dyn ProtocolCodec,
    source: &AttemptSource,
    context: &CallContext,
    bus: Option<&hooks::ModelHookBus>,
    model: &ModelRef,
    purpose: CallPurpose,
    attempt: u32,
    can_repeat: bool,
    replay: bool,
    signal: &CancellationToken,
    pending_request: Option<ModelRequestView>,
    pending_call: Option<AdapterCall>,
) -> Result<OpenedAttempt, AttemptAction> {
    let retried_with_request = pending_request.is_some();
    let (mut encoded, mut call) = encode_attempt(
        provider,
        codec,
        source,
        context,
        pending_call,
        pending_request,
    )
    .map_err(AttemptAction::Finish)?;
    if call.is_none()
        && !retried_with_request
        && let AttemptSource::Structured { call: original, .. } = source
    {
        call = Some(original.clone());
    }
    let mut view = ModelRequestView::from_encoded(&encoded);
    let mut modified = retried_with_request;
    if let Some(bus) = bus {
        let resolution = bus
            .before(model, purpose, attempt, &view, call.as_ref(), signal)
            .await
            .map_err(AttemptAction::Finish)?;
        // waterfall 会原样返回输入。先区分直接改写的请求，再比较结构化调用重编码后的结果。
        let rewritten = resolution.request.filter(|request| request != &view);
        if let Some(new_call) = resolution.call {
            encoded = encode_for_source(provider, codec, source, context, &new_call)
                .map_err(AttemptAction::Finish)?;
            call = Some(new_call);
            let reencoded = ModelRequestView::from_encoded(&encoded);
            modified |= reencoded != view;
            view = reencoded;
        }
        if let Some(request) = rewritten {
            modified = true;
            encoded =
                apply_request_view(encoded, request.clone()).map_err(AttemptAction::Finish)?;
            view = request;
        }
        bus.started(model, attempt, &view, signal);
        if attempt > 1 {
            bus.retried(model, purpose, attempt, &view, signal);
        }
    }
    if signal.is_cancelled()
        || context.is_cancelled()
        || call.as_ref().is_some_and(|call| call.signal.is_cancelled())
    {
        return Err(AttemptAction::Finish(ErrorCategory::Cancelled.into()));
    }
    let agent = AgentPreference::matching(context, &provider.model)
        .filter(|_| provider.codec.builtin.is_some());
    // before Hook 可能异步等待，重发前再次核对路由代次。
    if (replay || agent.as_ref().is_some_and(|agent| agent.fallback()))
        && !context.model_route_still_current()
    {
        return Err(AttemptAction::Finish(ErrorCategory::Unavailable.into()));
    }
    if let Some(agent) = &agent {
        agent.sent(context);
    }
    let debug = attempt_debug(provider, call.as_ref());
    match provider
        .open_frames(
            codec,
            encoded,
            context.clone(),
            debug,
            attempt,
            signal,
            agent.as_deref().filter(|_| !modified),
        )
        .await
    {
        Ok((frames, decode, status, observation)) => Ok(OpenedAttempt {
            frames,
            decode,
            status,
            observation,
            view,
            call,
        }),
        Err((error, rejected)) => {
            let failure = CallFailure::from(error);
            let category = failure.category;
            let outcome = if let Some(bus) = bus {
                bus.failed(
                    model,
                    purpose,
                    attempt,
                    &view,
                    call.as_ref(),
                    failure,
                    signal,
                    can_repeat && allow_hook_retry(attempt),
                )
                .await
            } else {
                Ok(TerminalOutcome::Done(failure))
            };
            match outcome {
                Ok(TerminalOutcome::Done(_))
                    if can_repeat
                        && rejected
                        && !signal.is_cancelled()
                        && !context.is_cancelled()
                        && !call.as_ref().is_some_and(|c| c.signal.is_cancelled())
                        && Instant::now() < context.deadline
                        && context.model_route_still_current()
                        && agent.is_some_and(|a| a.allow_fallback()) =>
                {
                    Err(AttemptAction::Fallback)
                }
                Ok(TerminalOutcome::Done(failure)) => Err(AttemptAction::Finish(failure)),
                Ok(TerminalOutcome::Retry { request, call }) => {
                    notify_failed_hook_retry(attempt, category, signal);
                    Err(AttemptAction::Retry { request, call })
                }
                Err(failure) => Err(AttemptAction::Finish(failure)),
            }
        }
    }
}

fn allow_hook_retry(attempt: u32) -> bool {
    attempt <= MAX_HOOK_RETRIES && AgentPreference::current().is_none_or(|agent| agent.can_retry())
}

#[allow(clippy::too_many_arguments)]
async fn settle_attempt(
    bus: Option<&hooks::ModelHookBus>,
    model: &ModelRef,
    purpose: CallPurpose,
    attempt: u32,
    can_repeat: bool,
    view: &ModelRequestView,
    call: Option<&AdapterCall>,
    signal: &CancellationToken,
    result: Result<ModelReply, CallFailure>,
    status: Option<u16>,
    usage: Option<ModelUsage>,
) -> AttemptOutcome {
    match result {
        Ok(reply) => {
            let outcome = match bus {
                Some(bus) => {
                    bus.finished(
                        model,
                        purpose,
                        attempt,
                        view,
                        call,
                        reply,
                        signal,
                        can_repeat && allow_hook_retry(attempt),
                    )
                    .await
                }
                None => Ok(TerminalOutcome::Done(reply)),
            };
            match outcome {
                Ok(TerminalOutcome::Done(reply)) => AttemptOutcome::Finish(Ok(reply)),
                Ok(TerminalOutcome::Retry { request, call }) => {
                    AttemptOutcome::Retry { request, call }
                }
                Err(failure) => AttemptOutcome::Finish(Err(failure)),
            }
        }
        Err(mut failure) => {
            let category = failure.category;
            if failure.status_code.is_none() {
                failure.status_code = status;
            }
            if failure.usage.is_none() {
                failure.usage = usage;
            }
            let outcome = match bus {
                Some(bus) => {
                    bus.failed(
                        model,
                        purpose,
                        attempt,
                        view,
                        call,
                        failure,
                        signal,
                        can_repeat && allow_hook_retry(attempt),
                    )
                    .await
                }
                None => Ok(TerminalOutcome::Done(failure)),
            };
            match outcome {
                Ok(TerminalOutcome::Done(failure)) => AttemptOutcome::Finish(Err(failure)),
                Ok(TerminalOutcome::Retry { request, call }) => {
                    notify_failed_hook_retry(attempt, category, signal);
                    AttemptOutcome::Retry { request, call }
                }
                Err(failure) => AttemptOutcome::Finish(Err(failure)),
            }
        }
    }
}

// Only retries requested by a failed hook produce a session error.
fn notify_failed_hook_retry(attempt: u32, category: ErrorCategory, signal: &CancellationToken) {
    use cac_llm_contracts::request_log::{AttemptEvent, RetryDecision, observe_attempt};
    if !signal.is_cancelled() {
        observe_attempt(AttemptEvent::RetryScheduled(RetryDecision {
            retry_number: attempt,
            max_retries: MAX_HOOK_RETRIES,
            delay: std::time::Duration::ZERO,
            error_category: category,
        }));
    }
}

type DecodedTerminal = Arc<Mutex<Option<(Result<ModelReply, CallFailure>, Option<ModelUsage>)>>>;

#[allow(clippy::too_many_arguments)]
#[allow(clippy::result_large_err)]
fn decode_attempt(
    codec: Arc<dyn ProtocolCodec>,
    frames: model_access_contracts::inference::FrameStream,
    decode: DecodeContext,
    bus: Option<Arc<hooks::ModelHookBus>>,
    model: ModelRef,
    attempt: u32,
    agent_id: Option<String>,
    session_id: Option<String>,
    signal: CancellationToken,
    status: Option<u16>,
    allow_tool_chunks: bool,
) -> (
    model_access_contracts::inference::ChunkStream,
    DecodedTerminal,
) {
    let flags = bus
        .as_deref()
        .map(hooks::chunk_hook_flags)
        .unwrap_or_default();
    let terminal: DecodedTerminal = Arc::new(Mutex::new(None));
    let slot = terminal.clone();
    (
        Box::pin(async_stream::stream! {
            let mut decoded = codec.decode_structured(frames, &decode);
            let mut usage: Option<ModelUsage> = None;
            let mut result: Option<Result<ModelReply, CallFailure>> = None;
        loop {
            let item = tokio::select! {
                biased;
                _ = signal.cancelled() => {
                    result = Some(Err(ErrorCategory::Cancelled.into()));
                    break;
                }
                item = decoded.next() => item,
            };
            let Some(item) = item else {
                break;
            };
            match item {
                    Ok(Chunk::Finish(finish)) => {
                        result = Some(finish);
                        break;
                    }
                    Ok(chunk) => {
                    let chunk = match filter_chunk(
                        bus.as_deref(),
                        flags,
                        &model,
                            attempt,
                            agent_id.as_deref(),
                            session_id.as_deref(),
                            &signal,
                            chunk,
                        )
                        .await
                        {
                            Ok(chunk) => chunk,
                            Err(failure) => {
                                result = Some(Err(failure));
                                break;
                            }
                        };
                        if !allow_tool_chunks && is_tool_chunk(&chunk) {
                            let mut failure: CallFailure =
                                agent_model_inference_support::protocol_failure(
                                    ErrorCategory::Validation,
                                )
                                .into();
                            if failure.status_code.is_none() {
                                failure.status_code = status;
                            }
                            result = Some(Err(failure));
                            break;
                        }
                        if let Chunk::Usage(receipt) = &chunk {
                            usage = Some(*receipt);
                        }
                        yield chunk;
                        if signal.is_cancelled() {
                            result = Some(Err(ErrorCategory::Cancelled.into()));
                            break;
                        }
                    }
                    Err(failure) => {
                        result = Some(Err(failure.terminal));
                        break;
                    }
                }
            }
            *slot
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()) =
                Some((result.unwrap_or_else(|| Err(truncated_call_failure())), usage));
        }),
        terminal,
    )
}

fn allows_tool_chunks(source: &AttemptSource) -> bool {
    matches!(
        source,
        AttemptSource::Structured {
            allow_tool_chunks: true,
            ..
        }
    )
}

fn is_tool_chunk(chunk: &Chunk) -> bool {
    matches!(
        chunk,
        Chunk::ToolCallDelta { .. }
            | Chunk::BlockCompleted {
                block: ContentBlock::ToolUse { .. },
                ..
            }
    )
}

#[allow(clippy::result_large_err)]
fn encode_attempt(
    provider: &HttpsModelProvider,
    codec: &dyn ProtocolCodec,
    source: &AttemptSource,
    context: &CallContext,
    pending_call: Option<AdapterCall>,
    pending_request: Option<ModelRequestView>,
) -> Result<(EncodedRequest, Option<AdapterCall>), CallFailure> {
    if let Some(call) = pending_call {
        let mut encoded = encode_for_source(provider, codec, source, context, &call)?;
        if let Some(request) = pending_request {
            encoded = apply_request_view(encoded, request)?;
        }
        return Ok((encoded, Some(call)));
    }
    if let Some(request) = pending_request {
        return Ok((fresh_encoded(request)?, None));
    }
    match source {
        AttemptSource::Structured {
            call,
            remaining_tokens,
            ..
        } => {
            if !matches!(
                provider.codec.builtin,
                Some(
                    super::HttpsModelProtocol::OpenAiChat
                        | super::HttpsModelProtocol::OpenAiResponses
                )
            ) {
                return Err(ErrorCategory::Validation.into());
            }
            let encoded = provider.encode_adapter_call(
                codec,
                call,
                *remaining_tokens,
                provider.format,
                context,
            )?;
            Ok((encoded, Some(call.clone())))
        }
        AttemptSource::Kernel {
            messages,
            remaining_tokens,
            remaining_cost_micros,
            format,
        } => {
            let request = KernelModelRequest {
                messages: messages.as_slice(),
                remaining_tokens: *remaining_tokens,
                remaining_cost_micros: *remaining_cost_micros,
            };
            let encoded = provider.encode_call(codec, &request, context, *format)?;
            Ok((encoded, None))
        }
    }
}

#[allow(clippy::result_large_err)]
fn encode_for_source(
    provider: &HttpsModelProvider,
    codec: &dyn ProtocolCodec,
    source: &AttemptSource,
    context: &CallContext,
    call: &AdapterCall,
) -> Result<EncodedRequest, CallFailure> {
    match source {
        AttemptSource::Structured {
            remaining_tokens, ..
        } => provider.encode_adapter_call(codec, call, *remaining_tokens, provider.format, context),
        AttemptSource::Kernel {
            messages,
            remaining_tokens,
            remaining_cost_micros,
            format,
        } => {
            let request = KernelModelRequest {
                messages: messages.as_slice(),
                remaining_tokens: *remaining_tokens,
                remaining_cost_micros: *remaining_cost_micros,
            };
            provider.encode_call(codec, &request, context, *format)
        }
    }
}

#[allow(clippy::result_large_err)]
fn fresh_encoded(view: ModelRequestView) -> Result<EncodedRequest, CallFailure> {
    apply_request_view(
        EncodedRequest {
            method: HttpMethod::Post,
            endpoint: Endpoint {
                path: String::new(),
                query: None,
            },
            headers: Vec::new(),
            body: Vec::new(),
            streaming: true,
            applied: Vec::new(),
            degraded: Vec::new(),
            queue_eligible: true,
        },
        view,
    )
}

#[allow(clippy::result_large_err)]
fn apply_request_view(
    encoded: EncodedRequest,
    view: ModelRequestView,
) -> Result<EncodedRequest, CallFailure> {
    let method = match view.method.as_str() {
        "POST" => HttpMethod::Post,
        "GET" => HttpMethod::Get,
        "DELETE" => HttpMethod::Delete,
        _ => return Err(invalid_hook_request()),
    };
    if view.path.trim().is_empty() {
        return Err(invalid_hook_request());
    }
    Ok(EncodedRequest {
        method,
        endpoint: Endpoint {
            path: view.path,
            query: view.query,
        },
        headers: view.headers,
        body: view.body,
        streaming: view.streaming,
        applied: encoded.applied,
        degraded: encoded.degraded,
        queue_eligible: encoded.queue_eligible,
    })
}

fn invalid_hook_request() -> CallFailure {
    let mut failure = CallFailure::from(ErrorCategory::Validation);
    failure.error_code = Some("MODEL_HOOK_INVALID_REQUEST".to_owned());
    failure.raw_error = Some("hook returned an invalid model request".to_owned());
    failure
}

fn truncated_call_failure() -> CallFailure {
    CallFailure::from(Truncation::InternalStream.failure())
}

fn attempt_debug(provider: &HttpsModelProvider, call: Option<&AdapterCall>) -> RequestBodyDebug {
    // The optional body dump includes all vendor fields. Never persist private extensions.
    if provider.extensions.as_deref().is_some_and(|options| {
        !options.body.is_empty()
            || options.metadata_passthrough
            || (options.allow_environment && crate::env_access::extra_body().is_some())
    }) {
        return RequestBodyDebug::default();
    }
    match call {
        Some(call) => RequestBodyDebug::capture(
            provider.endpoint.path(),
            call.tools
                .iter()
                .map(|tool| (tool.name.as_str(), tool.defer_loading.unwrap_or(false))),
        ),
        None => RequestBodyDebug::capture(provider.endpoint.path(), []),
    }
}

fn map_kernel_chunks(
    chunks: model_access_contracts::inference::ChunkStream,
    status: Arc<Mutex<Option<u16>>>,
    builtin: bool,
) -> impl futures_util::Stream<Item = ModelChunk> {
    let mut chunks = chunks;
    async_stream::stream! {
        let mut usage = None;
        while let Some(chunk) = chunks.next().await {
            if let Chunk::Usage(receipt) = &chunk {
                usage = Some(*receipt);
            }
            match kernel_chunk(chunk, None, usage) {
                Ok(Some(chunk)) => {
                    let finished = matches!(chunk, ModelChunk::Finish(_));
                    yield chunk;
                    if finished {
                        return;
                    }
                }
                Ok(None) => {}
                Err(mut failure) => {
                    if builtin {
                        failure =
                            agent_model_inference_support::protocol_failure(failure.category);
                    }
                    let status = *status
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    yield ModelChunk::Finish(Err(decoded_failure(failure, status, usage)));
                    return;
                }
            }
        }
        let status = *status
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        yield ModelChunk::Finish(Err(decoded_failure(
            Truncation::InternalStream.failure(),
            status,
            usage,
        )));
    }
}

fn kernel_chunk(
    chunk: Chunk,
    status: Option<u16>,
    usage: Option<ModelUsage>,
) -> Result<Option<ModelChunk>, ModelFailure> {
    Ok(Some(match chunk {
        Chunk::Start(header) => ModelChunk::Start(ModelStreamHeader {
            message_id: header.model_request_id,
            model_id: Some(header.resolved_model_id),
        }),
        Chunk::TextDelta { block_index, text } => ModelChunk::TextDelta { block_index, text },
        Chunk::BlockCompleted { block_index, block } => {
            let block = match block {
                ContentBlock::Text { text, .. } => ModelContentBlock::Text { text },
                ContentBlock::ToolUse { .. } => return Err(ErrorCategory::Validation.into()),
                _ => return Ok(None),
            };
            ModelChunk::BlockCompleted {
                block_index,
                block,
                validated_usage: usage,
            }
        }
        Chunk::Finish(finish) => ModelChunk::Finish(match finish {
            Err(failure) => Err(decoded_failure(
                failure.into_kernel_failure(),
                status,
                usage,
            )),
            Ok(reply) => {
                let mut text = String::new();
                for block in reply.content {
                    match block {
                        ContentBlock::Text { text: content, .. } => text.push_str(&content),
                        ContentBlock::ToolUse { .. } => {
                            return Err(ErrorCategory::Validation.into());
                        }
                        _ => {}
                    }
                }
                Ok(KernelModelReply {
                    action: ModelAction::Final(text),
                    usage: reply.usage,
                })
            }
        }),
        _ => return Ok(None),
    }))
}

fn preserve_status(mut failure: CallFailure, status: Option<u16>) -> ModelFailure {
    failure.status_code = failure.status_code.or(status);
    failure.into_kernel_failure()
}

fn decoded_failure(
    mut failure: ModelFailure,
    status: Option<u16>,
    usage: Option<ModelUsage>,
) -> ModelFailure {
    if let (None, Some(status)) = (failure.upstream_status(), status) {
        failure = failure.with_upstream_status(status);
    }
    let known = failure.usage.or(usage);
    failure.with_usage(known)
}

fn map_send_failure(codec: &dyn ProtocolCodec, failure: SendFailure) -> ModelFailure {
    match failure {
        SendFailure::Raw(raw) => {
            let status = raw.status_code;
            preserve_status(codec.normalize_error(raw).terminal, status)
        }
        SendFailure::Normalized(failure) => failure.terminal.into_kernel_failure(),
    }
}
