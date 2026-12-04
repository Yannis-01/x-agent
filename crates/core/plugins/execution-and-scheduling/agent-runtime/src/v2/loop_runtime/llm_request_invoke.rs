use super::{LoopContext, LoopEngine};
use crate::plugin::LlmRuntimeService;
use agent_runtime_contracts::execution_and_scheduling::{LoopErrorReason, UsageSummary};
use cordis_plugin_sdk::ServiceLookupError;
use core_contracts::{ErrorCategory, ModelFailureDetail};
use futures_util::StreamExt;
use model_access_contracts::inference::{
    AdapterMessage, CallFailure, Chunk, ContentBlock, CoreError, LlmRuntimeApi, MessageContent,
    ModelTargetOptions, ModelUsage, PrepareCallOptions, Role,
};
use std::collections::BTreeMap;

impl LoopEngine {
    pub(super) async fn llm_request(
        &self,
        ctx: &mut LoopContext,
    ) -> Result<(), (LoopErrorReason, String)> {
        let Some(plugin_ctx) = &self.plugin_ctx else {
            return Ok(());
        };
        let service = match plugin_ctx.get::<LlmRuntimeService>() {
            Ok(service) => service,
            Err(ServiceLookupError::Missing { .. } | ServiceLookupError::Undeclared { .. }) => {
                return Ok(());
            }
            Err(error) => return Err((LoopErrorReason::HandlerFailed, error.to_string())),
        };
        service
            .call_async(|service, _| async move { request_model(ctx, service.0.as_ref()).await })
            .await
            .map_err(|error| (LoopErrorReason::HandlerFailed, error.to_string()))?
    }
}

async fn request_model(
    ctx: &mut LoopContext,
    model: &dyn LlmRuntimeApi,
) -> Result<(), (LoopErrorReason, String)> {
    let Some(request) = ctx.current_turn.request.take() else {
        return Err((
            LoopErrorReason::InvalidRequest,
            "missing model request context".into(),
        ));
    };
    let signal = request.signal.clone();
    let selected = &ctx.input.agent_context.model;
    let options = PrepareCallOptions {
        target: Some(ModelTargetOptions {
            route: Some(selected.provider.clone()),
            model_id: Some(selected.model.clone()),
        }),
        ..Default::default()
    };
    let prepared = match model.prepare_call(Some(options), Some(signal)).await {
        Ok(prepared) => prepared,
        Err(error) => {
            ctx.recoverable = error == CoreError::Timeout;
            return Err(prepare_error(error));
        }
    };
    let mut chunks = prepared.stream(request);
    let mut tools = BTreeMap::new();
    let mut usage = None;
    let mut attempt = None;
    while let Some(chunk) = chunks.next().await {
        match chunk {
            Chunk::BlockStart(header) if attempt != Some(header.attempt_id) => {
                attempt = Some(header.attempt_id);
                tools.clear();
                usage = None;
            }
            Chunk::BlockCompleted {
                block_index,
                block: block @ ContentBlock::ToolUse { .. },
            } => {
                tools.insert(block_index, block);
            }
            Chunk::Usage(value) => usage = Some(value),
            Chunk::Finish(Ok(reply)) => {
                ctx.record_model_usage(true, Some(&loop_usage(reply.usage)));
                ctx.payload.turn.model_response = reply
                    .content
                    .iter()
                    .filter_map(|block| match block {
                        ContentBlock::Text { text, .. } => Some(text.as_str()),
                        _ => None,
                    })
                    .collect();
                ctx.current_turn.tool_calls = tools.into_values().collect();
                ctx.payload.turn.tool_calls = ctx
                    .current_turn
                    .tool_calls
                    .iter()
                    .filter_map(|block| match block {
                        ContentBlock::ToolUse { name, .. } => Some(name.clone()),
                        _ => None,
                    })
                    .collect();
                ctx.current_turn.model_content = reply.content;
                return Ok(());
            }
            Chunk::Finish(Err(error)) => return Err(finish_error(ctx, error, usage)),
            _ => {}
        }
    }
    ctx.record_model_usage(true, usage.map(loop_usage).as_ref());
    Err((
        LoopErrorReason::HandlerFailed,
        "model stream ended without a result".into(),
    ))
}

impl LoopContext {
    pub(super) fn remember_model_exchange(&mut self) {
        let content = std::mem::take(&mut self.current_turn.model_content)
            .into_iter()
            .filter(|block| !matches!(block, ContentBlock::ToolUse { .. }))
            .collect::<Vec<_>>();
        if content.is_empty() {
            return;
        }
        self.model_history.push(AdapterMessage {
            role: Role::Assistant,
            content: MessageContent::Blocks(content),
        });
    }
}

fn loop_usage(usage: ModelUsage) -> UsageSummary {
    UsageSummary {
        prompt_tokens: usage.input_tokens,
        completion_tokens: usage.output_tokens,
        ..UsageSummary::default()
    }
}

fn prepare_error(error: CoreError) -> (LoopErrorReason, String) {
    let reason = match error {
        CoreError::Cancelled => LoopErrorReason::Cancelled,
        CoreError::InvalidConfig => LoopErrorReason::InvalidRequest,
        CoreError::Timeout => LoopErrorReason::Transient,
        _ => LoopErrorReason::HandlerFailed,
    };
    (reason, error.to_string())
}

fn finish_error(
    ctx: &mut LoopContext,
    error: CallFailure,
    usage: Option<ModelUsage>,
) -> (LoopErrorReason, String) {
    let failure = error.into_kernel_failure();
    ctx.record_model_usage(true, failure.usage.or(usage).map(loop_usage).as_ref());
    let reason = if failure.detail() == Some(ModelFailureDetail::ContextWindowExceeded) {
        LoopErrorReason::ContextLimitExceeded
    } else {
        match failure.category {
            ErrorCategory::Cancelled => LoopErrorReason::Cancelled,
            ErrorCategory::Validation => LoopErrorReason::InvalidRequest,
            ErrorCategory::Timeout | ErrorCategory::RateLimited => LoopErrorReason::Transient,
            _ => LoopErrorReason::HandlerFailed,
        }
    };
    ctx.recoverable = matches!(
        reason,
        LoopErrorReason::ContextLimitExceeded | LoopErrorReason::Transient
    );
    (reason, failure.public_code().into())
}
