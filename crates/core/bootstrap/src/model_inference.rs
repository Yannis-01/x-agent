//! Request-scoped model invocation. The host supplies authenticated context.

use agent_runtime_contracts::TurnAdmissionScope;
use codeagent_plugin_agent_runtime::v1::agent_loop::TurnModelRuntime;
use core_contracts::{
    CallContext, CancellationToken, ErrorCategory, KernelMessage, KernelModelRequest, Modality,
    ModelAction, ModelCapabilities, ModelChunk, ModelContentBlock, ModelFailure,
    ModelFailureDetail, ModelRef, ModelRouteScope, TextToolCall, TextToolFeedback,
};
use futures_util::StreamExt;
use model_access_contracts::{
    ModelSelectionBackend,
    inference::{
        AdapterCall, BlockHeader, CallControls, CallFailure, CallPurpose, Chunk, ChunkStream,
        CodecHandle, ContentBlock, CoreError, LlmRuntimeApi, MessageContent, ModelContextWindow,
        ModelInfo, ModelReply, ModelTargetOptions, PROTOCOL_PROFILE_UNREGISTERED,
        PrepareCallOptions, PreparedCall, ProtocolCodec, ProtocolProfile, RetryHint, Role,
        RuntimeFuture, StopReason, TransportPreference,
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

/// 为已验证的 Turn Provider 创建每次模型调用的运行时。
pub(crate) struct BoundTurnRuntime<'a>(pub &'a ModelProviderService);

impl TurnModelRuntime for BoundTurnRuntime<'_> {
    fn bind(
        &self,
        request: &KernelModelRequest<'_>,
        context: CallContext,
    ) -> Box<dyn LlmRuntimeApi + '_> {
        Box::new(ScopedModelRuntime {
            source: RouteSource::Turn {
                provider: self.0,
                budget: TurnBudget {
                    tokens: request.remaining_tokens,
                    cost_micros: request.remaining_cost_micros,
                },
            },
            context,
        })
    }
}

#[derive(Clone, Copy)]
struct TurnBudget {
    /// Remaining output budget available to this model step.
    tokens: u64,
    /// Remaining cost in micros available to the bound provider.
    cost_micros: u64,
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

/// Runs inference with the caller identity, model visibility and deadline supplied by the host.
pub(crate) struct ScopedModelRuntime<'a> {
    source: RouteSource<'a>,
    context: CallContext,
}

enum RouteSource<'a> {
    Catalog(CatalogScope<'a>),
    Turn {
        provider: &'a ModelProviderService,
        budget: TurnBudget,
    },
}

struct CatalogScope<'a> {
    catalog: &'a LlmRuntime,
    selector: Option<&'a dyn ModelSelectionBackend>,
    routes: Option<&'a ModelRouteScope>,
}

impl<'a> ScopedModelRuntime<'a> {
    /// Creates a handle for an authorized catalogue caller. The optional selector supplies the
    /// session or user default model, and `routes` supplies workspace-specific visibility.
    pub(crate) fn for_catalog(
        catalog: &'a LlmRuntime,
        selector: Option<&'a dyn ModelSelectionBackend>,
        routes: Option<&'a ModelRouteScope>,
        context: CallContext,
    ) -> Self {
        Self {
            source: RouteSource::Catalog(CatalogScope {
                catalog,
                selector,
                routes,
            }),
            context,
        }
    }
}

impl CatalogScope<'_> {
    /// Resolves an explicit model in the visible catalogue or the default for `context`.
    /// A bare model ID must match one provider. A bare route must match the resolved default.
    fn target(
        &self,
        target: Option<ModelTargetOptions>,
        context: &CallContext,
    ) -> Result<ModelRef, CoreError> {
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
        let model = match (self.selector, &context.session_id) {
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
    /// Selects and binds the route for one dispatch. `options` supplies target and control
    /// overrides for a catalogue caller. A Turn uses the provider previously verified by the
    /// scheduler. `signal` adds cancellation alongside the host context's token and deadline.
    /// The returned handle validates `AdapterCall` when the caller starts reading its stream.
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
            let (route, budget) = match &self.source {
                RouteSource::Catalog(scope) => {
                    let model = scope.target(options.target, &self.context)?;
                    let route = match scope.routes {
                        Some(routes) => scope.catalog.bind_model_for(routes, &model),
                        None => scope.catalog.bind_model(&model),
                    }?;
                    (route, None)
                }
                RouteSource::Turn { provider, budget } => {
                    if options.target.is_some() {
                        return Err(CoreError::InvalidConfig);
                    }
                    (provider.bind_model()?, Some(*budget))
                }
            };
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
            let model = route.model_ref().clone();
            let context = self.context.clone();
            Ok(PreparedCall::new(
                ModelInfo {
                    model: model.clone(),
                    capabilities: route.model_capabilities().clone(),
                },
                RetryHint {
                    max_attempts: route.retry_max_attempts(),
                },
                None,
                move |call| stream_route(route, model, context, signal, controls, call, budget),
            ))
        })
    }

    fn model_context_window(
        &self,
        target: Option<ModelTargetOptions>,
    ) -> RuntimeFuture<'_, ModelContextWindow> {
        Box::pin(async move {
            let (model, context_window) = match &self.source {
                RouteSource::Catalog(scope) => {
                    let model = scope.target(target, &self.context)?;
                    let window = scope
                        .catalog
                        .model_capabilities_for(scope.routes, &model)
                        .and_then(|capabilities| capabilities.context_window);
                    (model, window)
                }
                RouteSource::Turn { provider, .. } => {
                    if target.is_some() {
                        return Err(CoreError::InvalidConfig);
                    }
                    let route = provider.bind_model()?;
                    (
                        route.model_ref().clone(),
                        route.model_capabilities().context_window,
                    )
                }
            };
            let context_window = context_window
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

/// Validates and dispatches `call` on the prepared `route`. The effective request uses the
/// prepared `controls`, the host `context`, and the caller's request budget. `signal` carries
/// preparation-time cancellation. `turn` supplies the kernel's remaining token and cost budget.
/// The stream yields adapter chunks and a single terminal success or failure with usage.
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
        let source = dispatch_bound(route, request, context, signal, Some(call.signal), turn.is_none());
        let mut source = if turn.is_some() {
            crate::observability::component::observe_model_stream(source)
        } else {
            source
        };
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

/// Opens the bound adapter lazily and enforces the deadline plus host, preparation and input
/// cancellation. `emit_tokens` forwards text via the context for callers using that sink.
/// AgentLoop reads text chunks directly from the stream.
fn dispatch_bound(
    mut route: BoundRoute,
    request: KernelModelRequest<'_>,
    context: CallContext,
    prepare_signal: Option<CancellationToken>,
    input_signal: Option<CancellationToken>,
    emit_tokens: bool,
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
            if emit_tokens && let ModelChunk::TextDelta { text, .. } = &chunk {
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

/// Checks the actual request against the bound model and effective output limit, then projects
/// supported content to kernel messages. A trusted Turn may also carry its tool history.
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
