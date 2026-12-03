//! Request-scoped model invocation. The host supplies authenticated context.

use agent_runtime_contracts::TurnAdmissionScope;
use core_contracts::{
    CallContext, CancellationToken, ErrorCategory, KernelMessage, KernelModelProvider,
    KernelModelRequest, Modality, ModelAction, ModelCapabilities, ModelChunk, ModelContentBlock,
    ModelFailure, ModelFailureDetail, ModelRef, ModelRouteScope, TextProviderIdentity,
    TextToolCall, TextToolFeedback,
};
use futures_util::StreamExt;
use model_access_contracts::{
    ModelSelectionBackend,
    inference::{
        AdapterCall, AdapterMessage, BlockHeader, CallControls, CallFailure, CallParams,
        CallPurpose, Chunk, ChunkStream, CodecHandle, ContentBlock, CoreError, LlmRuntimeApi,
        MessageContent, ModelContextWindow, ModelInfo, ModelReply, ModelTargetOptions,
        PROTOCOL_PROFILE_UNREGISTERED, PrepareCallOptions, PreparedCall, ProtocolCodec,
        ProtocolProfile, RetryHint, Role, RuntimeFuture, StopReason, SystemBlock,
        TransportPreference,
    },
    services::{BoundModelRoute as BoundRoute, LlmRuntime, ModelProviderService},
};
use std::{
    collections::BTreeMap,
    num::NonZeroU32,
    sync::Arc,
    time::{Duration, Instant},
};

#[cfg(test)]
#[path = "../tests/unit/model_inference.rs"]
mod tests;

const MODEL_UNAVAILABLE: CoreError = CoreError::Unavailable {
    code: "MODEL_UNAVAILABLE",
};

/// 门 B 的 Turn 已由宿主验证固定路由和配置身份，保留内核端口与观测器。
pub(crate) struct TurnModelProvider<'a>(pub &'a ModelProviderService);

impl KernelModelProvider for TurnModelProvider<'_> {
    fn preflight(
        &self,
        request: &KernelModelRequest<'_>,
        context: &CallContext,
    ) -> Result<(), ErrorCategory> {
        self.0.preflight(request, context)?;
        let route = self.0.bind_model()?;
        require_text(route.model_capabilities(), !request.messages.is_empty())?;
        validate_window(
            route.model_capabilities(),
            None,
            u32::try_from(request.remaining_tokens).ok(),
        )
        .map_err(|failure| failure.category)
    }

    fn text_provider_identity(&self) -> Option<TextProviderIdentity> {
        self.0.text_provider_identity()
    }

    fn approval_provider_identity(&self) -> Option<TextProviderIdentity> {
        self.0.approval_provider_identity()
    }

    fn pins_dispatch_configuration(&self) -> bool {
        self.0.pins_dispatch_configuration()
    }

    async fn complete(
        &self,
        request: KernelModelRequest<'_>,
        context: CallContext,
    ) -> Result<core_contracts::ModelReply, ModelFailure> {
        let route = self.0.bind_model()?;
        let input = turn_input(&request, &context);
        let budget = TurnBudget {
            tokens: request.remaining_tokens,
            cost_micros: request.remaining_cost_micros,
        };
        let prepared = prepare_bound(route, context, None, CallControls::default(), Some(budget));
        kernel_reply(
            prepared
                .complete(input)
                .await
                .map_err(CallFailure::into_kernel_failure)?,
        )
    }
}

#[derive(Clone, Copy)]
struct TurnBudget {
    tokens: u64,
    cost_micros: u64,
}

fn turn_input(request: &KernelModelRequest<'_>, context: &CallContext) -> AdapterCall {
    let mut system = Vec::new();
    let mut messages = Vec::new();
    for message in request.messages {
        let text = |text: &str| MessageContent::Text(text.to_owned());
        let block = |block| MessageContent::Blocks(vec![block]);
        let (role, content) = match message {
            KernelMessage::System(text) if messages.is_empty() => {
                system.push(SystemBlock {
                    text: text.clone(),
                    cache_control: None,
                });
                continue;
            }
            KernelMessage::System(text) => (
                Role::User,
                block(ContentBlock::Extension {
                    block_type: "kernel.system".into(),
                    payload: serde_json::json!(text),
                }),
            ),
            KernelMessage::RetrievedContext(text) => (
                Role::User,
                block(ContentBlock::Extension {
                    block_type: "kernel.retrieved_context".into(),
                    payload: serde_json::json!(text),
                }),
            ),
            KernelMessage::User(value) => (Role::User, text(value)),
            KernelMessage::Assistant(value) => (Role::Assistant, text(value)),
            KernelMessage::ToolCall(call) => (
                Role::Assistant,
                block(tool_block(
                    call.call_id.clone(),
                    tool_execution_contracts::services::text_tool_name(call.operation).into(),
                    serde_json::json!({"text": call.text}),
                )),
            ),
            KernelMessage::ToolResult { call_id, feedback } => {
                let (content, denied) = match feedback {
                    TextToolFeedback::Completed(value) => (Some(text(value)), false),
                    TextToolFeedback::Denied => (None, true),
                };
                (
                    Role::User,
                    block(ContentBlock::ToolResult {
                        tool_use_id: call_id.clone(),
                        content,
                        is_error: Some(denied),
                        cache_control: None,
                    }),
                )
            }
        };
        messages.push(AdapterMessage { role, content });
    }
    let mut params = CallParams::default();
    params.max_tokens = u32::try_from(request.remaining_tokens).ok();
    let mut metadata = model_access_contracts::inference::CallMetadata::default();
    metadata.legacy_event_sink = context.model_call_metadata().legacy_event_sink.clone();
    AdapterCall {
        messages,
        system,
        tools: Vec::new(),
        params,
        metadata,
        purpose: CallPurpose::Primary,
        budget: None,
        task_budget: None,
        signal: context.cancellation_token.clone(),
    }
}

fn kernel_tool(
    id: String,
    name: &str,
    input: &serde_json::Value,
) -> Result<TextToolCall, ErrorCategory> {
    use tool_execution_contracts::services::{TEXT_OPERATIONS, text_tool_name};
    let operation = TEXT_OPERATIONS
        .iter()
        .copied()
        .find(|op| text_tool_name(*op) == name)
        .ok_or(ErrorCategory::Validation)?;
    let text = input
        .as_object()
        .filter(|fields| fields.len() == 1)
        .and_then(|fields| fields.get("text"))
        .and_then(serde_json::Value::as_str)
        .ok_or(ErrorCategory::Validation)?;
    Ok(TextToolCall {
        call_id: id,
        operation,
        text: text.into(),
    })
}

fn kernel_reply(reply: ModelReply) -> Result<core_contracts::ModelReply, ModelFailure> {
    let usage = reply.usage;
    let invalid_reply = |category| ModelFailure::from(category).with_usage(Some(usage));
    let [block] =
        <[_; 1]>::try_from(reply.content).map_err(|_| invalid_reply(ErrorCategory::Validation))?;
    let action = match block {
        ContentBlock::Text { text, .. } => ModelAction::Final(text),
        ContentBlock::ToolUse {
            id, name, input, ..
        } => ModelAction::TextTool(kernel_tool(id, &name, &input).map_err(invalid_reply)?),
        _ => return Err(invalid_reply(ErrorCategory::Validation)),
    };
    Ok(core_contracts::ModelReply { action, usage })
}

pub(crate) struct ScopedModelRuntime<'a> {
    pub catalog: &'a LlmRuntime,
    pub selector: Option<&'a dyn ModelSelectionBackend>,
    pub routes: Option<&'a ModelRouteScope>,
    pub context: CallContext,
}

impl ScopedModelRuntime<'_> {
    fn target(&self, target: Option<ModelTargetOptions>) -> Result<ModelRef, CoreError> {
        let target = target.unwrap_or_default();
        if target
            .model_id
            .as_ref()
            .is_some_and(|id| id.trim().is_empty())
            || target
                .route
                .as_ref()
                .is_some_and(|route| route.trim().is_empty())
        {
            return Err(CoreError::InvalidConfig);
        }
        if let Some(model_id) = target.model_id {
            if let Some(provider_id) = target.route {
                return Ok(ModelRef {
                    provider_id,
                    model_id,
                });
            }
            let providers = self.routes.map_or_else(
                || self.catalog.providers(),
                |scope| self.catalog.providers_for(scope),
            );
            let mut matches = providers
                .into_iter()
                .filter(|provider| provider.models.contains(&model_id));
            let Some(provider) = matches.next() else {
                return Err(MODEL_UNAVAILABLE);
            };
            if matches.next().is_some() {
                return Err(CoreError::InvalidConfig);
            }
            return Ok(ModelRef {
                provider_id: provider.id,
                model_id,
            });
        }
        let admission = self.routes.map_or(TurnAdmissionScope::Launcher, |scope| {
            TurnAdmissionScope::Owner(&scope.owner_id)
        });
        let model = match (self.selector, &self.context.session_id) {
            (Some(selector), Some(session)) => selector
                .current(session.as_str(), admission)
                .map(|choice| choice.model)
                .map_err(|_| MODEL_UNAVAILABLE)?,
            (Some(selector), None) => match self.routes {
                Some(scope) => selector.initial_model_for(admission, scope),
                None => selector.initial_model(admission),
            }
            .map_err(|_| MODEL_UNAVAILABLE)?,
            (None, Some(_)) => return Err(MODEL_UNAVAILABLE),
            (None, None) => self
                .routes
                .map_or_else(
                    || self.catalog.effective_default(),
                    |scope| self.catalog.default_for(scope),
                )
                .ok_or(MODEL_UNAVAILABLE)?,
        };
        if target.route.is_some_and(|route| route != model.provider_id) {
            return Err(CoreError::InvalidConfig);
        }
        Ok(model)
    }
}

impl LlmRuntimeApi for ScopedModelRuntime<'_> {
    fn prepare_call(
        &self,
        options: Option<PrepareCallOptions>,
        signal: Option<CancellationToken>,
    ) -> RuntimeFuture<'_, PreparedCall> {
        Box::pin(async move {
            if self.context.is_cancelled()
                || signal.as_ref().is_some_and(CancellationToken::is_cancelled)
            {
                return Err(CoreError::Cancelled);
            }
            if Instant::now() >= self.context.deadline {
                return Err(CoreError::Timeout);
            }
            let options = options.unwrap_or_default();
            let model = self.target(options.target)?;
            let route = match self.routes {
                Some(scope) => self.catalog.bind_model_for(scope, &model),
                None => self.catalog.bind_model(&model),
            }
            .map_err(CoreError::from)?;
            if route.protocol_profile().is_some_and(|profile| {
                !codeagent_plugin_model_providers::HttpsCodecRegistry::builtins().contains(profile)
            }) {
                return Err(CoreError::Unavailable {
                    code: PROTOCOL_PROFILE_UNREGISTERED,
                });
            }
            let controls = options.controls.unwrap_or_default();
            if controls.max_output_tokens_override == Some(0) {
                return Err(CoreError::InvalidConfig);
            }
            Ok(prepare_bound(
                route,
                self.context.clone(),
                signal,
                controls,
                None,
            ))
        })
    }

    fn model_context_window(
        &self,
        target: Option<ModelTargetOptions>,
    ) -> RuntimeFuture<'_, ModelContextWindow> {
        Box::pin(async move {
            let model = self.target(target)?;
            let context_window = self
                .catalog
                .model_capabilities_for(self.routes, &model)
                .and_then(|capabilities| capabilities.context_window)
                .filter(|size| *size > 0)
                .ok_or(MODEL_UNAVAILABLE)?;
            Ok(ModelContextWindow {
                model,
                context_window,
            })
        })
    }

    fn register_codec(
        &self,
        profile: ProtocolProfile,
        codec: Arc<dyn ProtocolCodec>,
    ) -> Result<CodecHandle, CoreError> {
        codeagent_plugin_model_providers::HttpsCodecRegistry::builtins()
            .register_native(profile, codec)
    }
}

fn prepare_bound(
    route: BoundRoute,
    context: CallContext,
    signal: Option<CancellationToken>,
    controls: CallControls,
    turn: Option<TurnBudget>,
) -> PreparedCall {
    let model = route.model_ref().clone();
    PreparedCall::new(
        ModelInfo {
            model: model.clone(),
            capabilities: route.model_capabilities().clone(),
        },
        RetryHint {
            max_attempts: route.retry_max_attempts(),
        },
        None,
        move |call| stream_route(route, model, context, signal, controls, call, turn),
    )
}

fn stream_route(
    route: BoundRoute,
    model: ModelRef,
    mut context: CallContext,
    signal: Option<CancellationToken>,
    controls: CallControls,
    call: AdapterCall,
    turn: Option<TurnBudget>,
) -> ChunkStream {
    Box::pin(async_stream::stream! {
        if context.is_cancelled() || call.signal.is_cancelled()
            || signal.as_ref().is_some_and(CancellationToken::is_cancelled)
        {
            yield Chunk::Finish(Err(ErrorCategory::Cancelled.into()));
            return;
        }
        let attempts = call.budget.as_ref().map_or(route.retry_max_attempts(), |budget| {
            context.deadline = context.deadline.min(budget.deadline);
            budget.max_attempts.min(route.retry_max_attempts())
        });
        context.set_model_max_attempts(attempts);
        if call.purpose != CallPurpose::Primary {
            context.enforce_model_single_shot();
        }
        if context.model_single_shot() {
            context.set_model_max_attempts(NonZeroU32::MIN);
        }
        if call.purpose == CallPurpose::AutoClassifier {
            context.deadline = context.deadline.min(Instant::now() + Duration::from_secs(8));
        }
        if Instant::now() >= context.deadline {
            yield Chunk::Finish(Err(ErrorCategory::Timeout.into()));
            return;
        }
        let capabilities = route.model_capabilities();
        let output_limit = controls.max_output_tokens_override
            .or(call.params.max_tokens)
            .or(capabilities.max_output_tokens);
        let output_limit = match (output_limit, capabilities.max_output_tokens) {
            (Some(limit), Some(maximum)) => Some(limit.min(maximum)),
            _ => output_limit,
        };
        let messages = match validate_call(&call, capabilities, output_limit, turn.is_some()) {
            Ok(messages) => messages,
            Err(failure) => {
                yield Chunk::Finish(Err(failure));
                return;
            }
        };
        for control in unsupported_controls(&call, &controls) {
            yield Chunk::Extension {
                block_index: None,
                kind: "control.degraded".into(),
                payload: serde_json::json!({"control": control, "reason": "unsupported_by_adapter"}),
            };
        }
        if call.metadata.legacy_event_sink.is_some() {
            context.set_model_call_metadata(core_contracts::CallMetadata {
                legacy_event_sink: call.metadata.legacy_event_sink,
            });
        }
        let request = KernelModelRequest {
            messages: &messages,
            remaining_tokens: output_limit.map_or_else(|| turn.map_or(u64::MAX, |budget| budget.tokens), u64::from),
            remaining_cost_micros: turn.map_or(0, |budget| budget.cost_micros),
        };
        let mut source = dispatch_bound(route, request, context, signal, Some(call.signal));
        let mut completed = BTreeMap::new();
        while let Some(chunk) = source.next().await {
            match chunk {
                ModelChunk::BlockStart(header) => yield Chunk::BlockStart(BlockHeader {
                    attempt_id: 1,
                    model_request_id: header.message_id,
                    generation: None,
                    resolved_model_id: model.model_id.clone(),
                    resolved_model_name: None,
                    logical_model_id: None,
                    logical_model_name: None,
                }),
                ModelChunk::TextDelta { block_index, text } => {
                    yield Chunk::TextDelta { block_index, text };
                }
                ModelChunk::BlockCompleted { block_index, block, .. } => {
                    let block = domain_block(block);
                    completed.insert(block_index, block.clone());
                    yield Chunk::BlockCompleted { block_index, block };
                }
                ModelChunk::Finish(result) => {
                    let result = result.map(|reply| {
                        let mut reply = domain_reply(reply);
                        if turn.is_none() && !completed.is_empty() {
                            reply.content = std::mem::take(&mut completed).into_values().collect();
                        }
                        reply
                    }).map_err(CallFailure::from);
                    if let Ok(reply) = &result {
                        yield Chunk::Usage(reply.usage.clone());
                    }
                    yield Chunk::Finish(result);
                    return;
                }
            }
        }
    })
}

fn dispatch_bound(
    mut route: BoundRoute,
    request: KernelModelRequest<'_>,
    context: CallContext,
    prepare_signal: Option<CancellationToken>,
    input_signal: Option<CancellationToken>,
) -> core_contracts::ModelChunkStream<'_> {
    Box::pin(async_stream::stream! {
        let mut source = match route.dispatch_chunks(request, context.clone()) {
            Ok(source) => source,
            Err(error) => {
                yield ModelChunk::Finish(Err(error.into()));
                return;
            }
        };
        let deadline = tokio::time::sleep_until(tokio::time::Instant::from_std(context.deadline));
        tokio::pin!(deadline);
        loop {
            let chunk = tokio::select! {
                biased;
                _ = context.cancellation_token.cancelled() => ModelChunk::Finish(Err(ErrorCategory::Cancelled.into())),
                _ = cancelled(prepare_signal.as_ref()) => ModelChunk::Finish(Err(ErrorCategory::Cancelled.into())),
                _ = cancelled(input_signal.as_ref()) => ModelChunk::Finish(Err(ErrorCategory::Cancelled.into())),
                _ = &mut deadline => ModelChunk::Finish(Err(ErrorCategory::Timeout.into())),
                item = source.next() => item.unwrap_or_else(|| {
                    ModelChunk::Finish(Err(ModelFailure::from_detail(ModelFailureDetail::Truncated)))
                }),
            };
            if let ModelChunk::TextDelta { text, .. } = &chunk {
                context.emit_token(text);
            }
            let finished = matches!(chunk, ModelChunk::Finish(_));
            yield chunk;
            if finished {
                return;
            }
        }
    })
}

async fn cancelled(signal: Option<&CancellationToken>) {
    match signal {
        Some(signal) => signal.cancelled().await,
        None => std::future::pending().await,
    }
}

fn validate_window(
    capabilities: &ModelCapabilities,
    input: Option<u64>,
    output_limit: Option<u32>,
) -> Result<(), ModelFailure> {
    if output_limit == Some(0) {
        return Err(ErrorCategory::Validation.into());
    }
    let Some(input) = input else { return Ok(()) };
    if capabilities
        .max_input_tokens
        .is_some_and(|limit| input > u64::from(limit))
    {
        return Err(ModelFailure::from_detail(
            ModelFailureDetail::ContextWindowExceeded,
        ));
    }
    if let Some(window) = capabilities.context_window.map(u64::from) {
        if input > window {
            return Err(ModelFailure::from_detail(
                ModelFailureDetail::ContextWindowExceeded,
            ));
        }
        if output_limit.is_some_and(|limit| input.saturating_add(u64::from(limit)) > window) {
            return Err(ModelFailure::from_detail(
                ModelFailureDetail::OutputLimitExceedsWindow,
            ));
        }
    }
    Ok(())
}

fn validate_call(
    call: &AdapterCall,
    capabilities: &ModelCapabilities,
    output_limit: Option<u32>,
    from_turn: bool,
) -> Result<Vec<KernelMessage>, CallFailure> {
    require_text(
        capabilities,
        !call.system.is_empty() || !call.messages.is_empty(),
    )?;
    validate_window(capabilities, call.metadata.input_token_count, output_limit)?;
    // The current kernel adapter accepts only normalized text and its built-in tools.
    if !call.tools.is_empty() || call.task_budget.is_some() {
        return Err(ErrorCategory::Validation.into());
    }
    let mut messages = Vec::with_capacity(call.system.len() + call.messages.len());
    messages.extend(
        call.system
            .iter()
            .map(|block| KernelMessage::System(block.text.clone())),
    );
    for message in &call.messages {
        if from_turn && let MessageContent::Blocks(blocks) = &message.content {
            match (&message.role, blocks.as_slice()) {
                (
                    Role::Assistant,
                    [
                        ContentBlock::ToolUse {
                            id, name, input, ..
                        },
                    ],
                ) => {
                    messages.push(KernelMessage::ToolCall(kernel_tool(
                        id.clone(),
                        name,
                        input,
                    )?));
                    continue;
                }
                (
                    Role::User,
                    [
                        ContentBlock::ToolResult {
                            tool_use_id,
                            content,
                            is_error,
                            ..
                        },
                    ],
                ) => {
                    let feedback = match (content, is_error) {
                        (Some(MessageContent::Text(text)), Some(false)) => {
                            TextToolFeedback::Completed(text.clone())
                        }
                        (None, Some(true)) => TextToolFeedback::Denied,
                        _ => return Err(ErrorCategory::Validation.into()),
                    };
                    messages.push(KernelMessage::ToolResult {
                        call_id: tool_use_id.clone(),
                        feedback,
                    });
                    continue;
                }
                (
                    Role::User,
                    [
                        ContentBlock::Extension {
                            block_type,
                            payload,
                        },
                    ],
                ) => {
                    let text = payload
                        .as_str()
                        .ok_or(ErrorCategory::Validation)?
                        .to_owned();
                    messages.push(match block_type.as_str() {
                        "kernel.system" => KernelMessage::System(text),
                        "kernel.retrieved_context" => KernelMessage::RetrievedContext(text),
                        _ => return Err(ErrorCategory::Validation.into()),
                    });
                    continue;
                }
                _ => {}
            }
        }
        let text = match &message.content {
            MessageContent::Text(text) => text.clone(),
            MessageContent::Blocks(blocks) => {
                let mut text = String::new();
                for block in blocks {
                    let ContentBlock::Text {
                        text: block_text, ..
                    } = block
                    else {
                        return Err(ErrorCategory::Validation.into());
                    };
                    text.push_str(block_text);
                }
                text
            }
        };
        messages.push(match message.role {
            Role::User => KernelMessage::User(text),
            Role::Assistant => KernelMessage::Assistant(text),
            _ => return Err(ErrorCategory::Validation.into()),
        });
    }
    Ok(messages)
}

fn require_text(capabilities: &ModelCapabilities, has_text: bool) -> Result<(), ErrorCategory> {
    if has_text
        && capabilities
            .input_modalities
            .as_ref()
            .is_some_and(|supported| !supported.contains(&Modality::Text))
    {
        return Err(ErrorCategory::Validation);
    }
    Ok(())
}

fn unsupported_controls(
    call: &AdapterCall,
    controls: &CallControls,
) -> impl Iterator<Item = &'static str> {
    [
        (controls.thinking.is_some(), "thinking"),
        (controls.effort_value.is_some(), "effort_value"),
        (
            controls.enable_prompt_caching || controls.skip_cache_write,
            "prompt_caching",
        ),
        (controls.tool_choice.is_some(), "tool_choice"),
        (controls.output_format.is_some(), "output_format"),
        (controls.speed.is_some(), "speed"),
        (controls.transport != TransportPreference::Auto, "transport"),
        (call.params.temperature.is_some(), "temperature"),
        (call.params.top_p.is_some(), "top_p"),
        (
            call.params.reasoning_effort_override.is_some(),
            "reasoning_effort_override",
        ),
    ]
    .into_iter()
    .filter_map(|(requested, control)| requested.then_some(control))
}

fn text_block(text: String) -> ContentBlock {
    ContentBlock::Text {
        text,
        citations: None,
        cache_control: None,
    }
}

fn tool_block(id: String, name: String, input: serde_json::Value) -> ContentBlock {
    ContentBlock::ToolUse {
        id,
        name,
        input,
        caller: None,
        cache_control: None,
    }
}

fn domain_block(block: ModelContentBlock) -> ContentBlock {
    match block {
        ModelContentBlock::Text { text } => text_block(text),
        ModelContentBlock::ToolUse { id, name, input } => tool_block(id, name, input),
    }
}

fn domain_reply(reply: core_contracts::ModelReply) -> ModelReply {
    let (block, finish) = match reply.action {
        ModelAction::Final(text) => (text_block(text), StopReason::EndTurn),
        ModelAction::TextTool(call) => (
            tool_block(
                call.call_id,
                tool_execution_contracts::services::text_tool_name(call.operation).into(),
                serde_json::json!({"text": call.text}),
            ),
            StopReason::ToolUse,
        ),
    };
    ModelReply {
        content: vec![block],
        usage: reply.usage,
        finish,
    }
}
