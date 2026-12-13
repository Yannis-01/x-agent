//! 兼容已有 Agent Loop 的模型适配器接口，调用统一的 Codec + Transport。

use super::{HttpsModelProvider, ResponseFormat};
use crate::transport::{CONNECT_TIMEOUT, HttpTransport, model_request};
use agent_model_inference_support::RequestBodyDebug;
use core_contracts::{
    CallContext, ErrorCategory, KernelMessage, KernelModelRequest, ModelAction, ModelAdapter,
    ModelChunk, ModelChunkStream, ModelContentBlock, ModelFailure, ModelFailureDetail, ModelReply,
    ModelStreamHeader, ModelUsage, TextToolFeedback,
};
use futures_util::{StreamExt, stream};
use model_access_contracts::inference::{
    AdapterCall, AdapterMessage, BlockHeader, CallFailure, CallMetadata, CallPurpose, Chunk,
    ContentBlock, DecodeContext, EffortValue, EncodeContext, EncodedRequest, FirstFrameClass,
    MessageContent, ProtocolCodec, Role, SendFailure, SystemBlock, ThinkingConfig, TimerSet,
    Transport, TransportPreference,
};
use model_providers_contracts::model_defaults::RequestOverrides;
use serde_json::json;
use std::{
    sync::{Arc, atomic::AtomicBool},
    time::{Duration, Instant},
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
        self.encode_adapter_call(codec, &call, request.remaining_tokens, format)
    }

    fn encode_adapter_call(
        &self,
        codec: &dyn ProtocolCodec,
        call: &AdapterCall,
        budget: u64,
        format: ResponseFormat,
    ) -> Result<EncodedRequest, CallFailure> {
        let context = self.encode_context(budget, format)?;
        if self.codec.builtin == Some(super::HttpsModelProtocol::OpenAiChat) {
            let thinking = self.chat_thinking(&context)?;
            agent_codec_openai_chat::OpenAiChatCodec::encode_with_thinking(call, &context, thinking)
        } else {
            codec.encode(call, &context)
        }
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
        Box::pin(
            stream::once(async move {
                let source = self.open_stream(codec, &request, context, format).await;
                match source {
                    Ok(stream) => stream,
                    Err(failure) => {
                        Box::pin(stream::once(async { ModelChunk::Finish(Err(failure)) }))
                    }
                }
            })
            .flatten(),
        )
    }

    /// 打开已编码的请求，把编解码器的结果映射为内核分片，并保留失败前已知用量。
    async fn open_stream(
        &self,
        codec: Arc<dyn ProtocolCodec>,
        request: &KernelModelRequest<'_>,
        context: CallContext,
        format: ResponseFormat,
    ) -> Result<ModelChunkStream<'static>, ModelFailure> {
        if !self.is_active() {
            return Err(ErrorCategory::Unavailable.into());
        }
        // 兼容请求没有声明工具，历史 ToolCall 不计为本轮工具。
        let debug = RequestBodyDebug::capture(self.endpoint.path(), []);
        let encoded = self
            .encode_call(codec.as_ref(), request, &context, format)
            .map_err(CallFailure::into_kernel_failure)?;
        let (frames, decode, status) = self
            .open_frames(codec.as_ref(), encoded, context, debug)
            .await?;
        let decoded = codec.decode(frames, &decode);
        let builtin = self.codec.builtin.is_some();
        Ok(Box::pin(stream::unfold(
            (decoded, None, false),
            move |(mut decoded, mut usage, finished)| async move {
                if finished {
                    return None;
                }
                let chunk = loop {
                    match decoded.next().await {
                        Some(Ok(Chunk::Usage(receipt))) => usage = Some(receipt),
                        Some(Ok(chunk)) => match kernel_chunk(chunk, status, usage) {
                            Ok(Some(chunk)) => break chunk,
                            Ok(None) => continue,
                            Err(mut failure) => {
                                if builtin {
                                    failure = agent_model_inference_support::protocol_failure(
                                        failure.category,
                                    );
                                }
                                break ModelChunk::Finish(Err(decoded_failure(
                                    failure, status, usage,
                                )));
                            }
                        },
                        Some(Err(failure)) => {
                            break ModelChunk::Finish(Err(decoded_failure(
                                failure.terminal.into_kernel_failure(),
                                status,
                                usage,
                            )));
                        }
                        None => {
                            break ModelChunk::Finish(Err(decoded_failure(
                                ModelFailure::from_detail(ModelFailureDetail::Truncated),
                                status,
                                usage,
                            )));
                        }
                    }
                };
                let finished = matches!(chunk, ModelChunk::Finish(_));
                Some((chunk, (decoded, usage, finished)))
            },
        )))
    }
    /// 发送结构化 Chat 请求并交付正文、思考及工具参数增量。无工具声明时拒绝上游工具调用。
    pub(super) fn structured_stream(
        &self,
        call: AdapterCall,
        context: CallContext,
        remaining_tokens: u64,
    ) -> model_access_contracts::inference::ChunkStream {
        let provider = self.clone();
        let has_tools = !call.tools.is_empty();
        Box::pin(async_stream::stream! {
            let result = async {
                if !provider.is_active() {
                    return Err(CallFailure::from(ErrorCategory::Unavailable));
                }
                if provider.codec.builtin != Some(super::HttpsModelProtocol::OpenAiChat) {
                    return Err(ErrorCategory::Validation.into());
                }
                let codec = provider.codec.codec.as_ref();
                let debug = RequestBodyDebug::capture(provider.endpoint.path(), call.tools.iter().map(|tool| {
                    (tool.name.as_str(), tool.defer_loading.unwrap_or(false))
                }));
                let encoded = provider.encode_adapter_call(codec, &call, remaining_tokens, provider.format)?;
                provider.open_frames(codec, encoded, context, debug).await.map_err(CallFailure::from)
            }.await;
            let (frames, decode, status) = match result {
                Ok(value) => value,
                Err(error) => {
                    yield Chunk::Finish(Err(error));
                    return;
                }
            };
            let mut decoded = provider.codec.codec.decode_structured(frames, &decode);
            while let Some(item) = decoded.next().await {
                let chunk = match item {
                    Ok(Chunk::Finish(Err(error))) => Chunk::Finish(Err(preserve_status(error, status).into())),
                    Ok(Chunk::ToolCallDelta { .. } | Chunk::BlockCompleted {
                        block: ContentBlock::ToolUse { .. }, ..
                    }) if !has_tools => Chunk::Finish(Err(preserve_status(
                        agent_model_inference_support::protocol_failure(ErrorCategory::Validation).into(),
                        status,
                    ).into())),
                    Ok(chunk) => chunk,
                    Err(failure) => Chunk::Finish(Err(preserve_status(failure.terminal, status).into())),
                };
                let finished = matches!(chunk, Chunk::Finish(_));
                yield chunk;
                if finished { return; }
            }
            yield Chunk::Finish(Err(ModelFailure::from_detail(ModelFailureDetail::Truncated).into()));
        })
    }

    /// 为本次 HTTP 出站绑定凭据、计时和取消令牌，返回上游帧及解码上下文。
    async fn open_frames(
        &self,
        codec: &dyn ProtocolCodec,
        encoded: EncodedRequest,
        context: CallContext,
        debug: RequestBodyDebug,
    ) -> Result<
        (
            model_access_contracts::inference::FrameStream,
            DecodeContext,
            Option<u16>,
        ),
        ModelFailure,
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
            model: self.model.clone(),
            active,
            require_current_route: self.codec.builtin.is_none(),
            has_model_content: self.codec.has_model_content,
            sent: AtomicBool::new(false),
        });
        let timers = TimerSet {
            connect: CONNECT_TIMEOUT,
            first_token: Duration::from_secs(480),
            stream_idle: Duration::from_secs(480),
            end_to_end: CONNECT_TIMEOUT
                .min(context.deadline.saturating_duration_since(Instant::now())),
        };
        let signal = context.cancellation_token.clone();
        let mut frames = transport
            .send(encoded, &timers, &signal)
            .await
            .map_err(|error| map_send_failure(codec, error))?;
        let status = frames.status_code;
        if let Some(first) = frames.frames.next().await {
            match first {
                Ok(frame) => {
                    if let FirstFrameClass::Failure(failure) = codec.classify_first_frame(&frame) {
                        return Err(preserve_status(failure.terminal, status));
                    }
                    frames.frames =
                        Box::pin(stream::once(async { Ok(frame) }).chain(frames.frames));
                }
                Err(raw) => {
                    return Err(preserve_status(codec.normalize_error(raw).terminal, status));
                }
            }
        }
        let decode = DecodeContext {
            streaming,
            capabilities: Arc::new(self.model_capabilities()),
            header: BlockHeader {
                attempt_id: 0,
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
        Ok((frames, decode, status))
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
                Ok(ModelReply {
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
