use super::{
    LoopContext, LoopEngine,
    part_events_invoke::{PartEventEmitter, ReplyModel},
    reply_events_invoke::ReplyEventEmitter,
    session_append_invoke::{append_completed_block, session_service},
};
use agent_runtime_contracts::execution_and_scheduling::{
    LoopErrorReason, LoopInput, ToolResult, UsageSummary,
};
use context_management_contracts::session::service::SessionService;
use cordis_plugin_sdk::{ServiceLookupError, ServiceRef};
use core_contracts::{
    CallContext, ErrorCategory, ModelFailureDetail, ModelRef, RequestId, SubjectId, TraceId,
};
use futures_util::StreamExt;
use model_access_contracts::{
    LlmRuntimeService,
    inference::{
        AdapterMessage, CallControls, CallFailure, Chunk, ContentBlock, CoreError, LlmRuntimeApi,
        MessageContent, ModelTargetOptions, ModelUsage, PrepareCallOptions, ReasoningDelta, Role,
    },
};
use std::{
    collections::BTreeMap,
    time::{Duration, Instant},
};

/// 单次模型调用的最长等待时间；取消由本次运行的取消令牌负责，这里只做兜底。
const MODEL_CALL_TIMEOUT: Duration = Duration::from_secs(600);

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
            Err(error) => {
                tracing::warn!(
                    target: super::LOG_TARGET,
                    error = ?error,
                    "llm_runtime_service_lookup_failed"
                );
                return match error {
                    ServiceLookupError::Missing { .. } | ServiceLookupError::Undeclared { .. } => {
                        Ok(())
                    }
                    error => Err((LoopErrorReason::HandlerFailed, error.to_string())),
                };
            }
        };
        let sessions = session_service(plugin_ctx)?;
        service
            .call_async(|service, _| async move {
                let api = service
                    .bind(call_context(&ctx.input), None)
                    .map_err(prepare_error)?;
                //后续删除start
                let mut parts = PartEventEmitter::new(
                    plugin_ctx,
                    ctx.input.session_id.as_str(),
                    reply_model(&ctx.input).clone(),
                );
                //后续删除end
                let mut replies = ReplyEventEmitter::new(
                    plugin_ctx,
                    ctx.input.session_id.clone(),
                    ctx.input.run_id.clone(),
                    ctx.current_turn.summary.turn_id.clone(),
                    reply_model(&ctx.input),
                );
                request_model(ctx, api.as_ref(), sessions, &mut parts, &mut replies).await
            })
            .await
            .map_err(|error| (LoopErrorReason::HandlerFailed, error.to_string()))?
    }
}

/// 模型调用的上下文：以本次 Run 标识请求，带上会话和取消信号，不属于任何轮次。
pub(super) fn call_context(input: &LoopInput) -> CallContext {
    let run_id = input.run_id.to_string();
    let mut context = CallContext::new(
        RequestId::new(run_id.clone()),
        TraceId::new(run_id),
        Instant::now() + MODEL_CALL_TIMEOUT,
        SubjectId::from(crate::PLUGIN_ID),
    );
    context.session_id = Some(input.session_id.clone());
    context.cancellation_token = input.cancellation.clone();
    context
}

/// 本次运行指定的模型和模式，写进助手消息开始事件；没有指定时相应字段为空。
fn reply_model(input: &LoopInput) -> ReplyModel {
    let selected = configured_model(input);
    ReplyModel {
        provider_id: selected
            .as_ref()
            .map(|selected| selected.provider_id.clone())
            .unwrap_or_default(),
        model_id: selected
            .as_ref()
            .map(|selected| selected.model_id.clone())
            .unwrap_or_default(),
        mode: input.agent_context.mode.clone().unwrap_or_default(),
    }
}

/// Convert a specified instance model into the catalog's model reference.
pub(super) fn configured_model(input: &LoopInput) -> Option<ModelRef> {
    let selected = input.agent_context.model.as_ref()?;
    if selected.provider.trim().is_empty() || selected.model.trim().is_empty() {
        return None;
    }
    Some(ModelRef {
        provider_id: selected.provider.clone(),
        model_id: selected.model.clone(),
    })
}

async fn request_model(
    ctx: &mut LoopContext,
    model: &dyn LlmRuntimeApi,
    sessions: Option<ServiceRef<SessionService>>,
    parts: &mut PartEventEmitter<'_>,
    replies: &mut ReplyEventEmitter<'_>,
) -> Result<(), (LoopErrorReason, String)> {
    let Some(request) = ctx.current_turn.request.take() else {
        return Err((
            LoopErrorReason::InvalidRequest,
            "missing model request context".into(),
        ));
    };
    let signal = request.signal.clone();
    let target = configured_model(&ctx.input).map(|selected| ModelTargetOptions {
        route: Some(selected.provider_id),
        model_id: Some(selected.model_id),
    });
    let controls = ctx
        .input
        .agent_context
        .model
        .as_ref()
        .and_then(|model| model.max_tokens)
        .map(|limit| {
            let mut controls = CallControls::default();
            controls.max_output_tokens_override = Some(u32::try_from(limit).unwrap_or(u32::MAX));
            controls
        });
    let options =
        (target.is_some() || controls.is_some()).then_some(PrepareCallOptions { target, controls });
    let prepared = match model.prepare_call(options, Some(signal)).await {
        Ok(prepared) => prepared,
        Err(error) => return Err(prepare_error(error)),
    };
    let mut chunks = prepared.stream(request);
    let session_id = ctx.input.session_id.clone();
    let mut tools = BTreeMap::new();
    let mut usage = None;
    let mut attempt = None;
    let print_chunks = super::log::model_chunk_logging_enabled();
    let mut chunk_sequence = 0i32;
    while let Some(chunk) = chunks.next().await {
        if print_chunks {
            chunk_sequence += 1i32;
            log_model_chunk(chunk_sequence, &chunk);
        }
        //后续删除start
        parts.on_chunk(&chunk);
        //后续删除end
        replies.on_chunk(&chunk);
        match chunk {
            Chunk::BlockStart(header) if attempt != Some(header.attempt_id) => {
                attempt = Some(header.attempt_id);
                tools.clear();
                usage = None;
            }
            Chunk::BlockCompleted { block_index, block } => {
                append_completed_block(sessions.as_ref(), &session_id, parts.message_id(), &block)
                    .await
                    .map_err(|error| (LoopErrorReason::HandlerFailed, error))?;
                if matches!(block, ContentBlock::ToolUse { .. }) {
                    tools.insert(block_index, block);
                }
            }
            Chunk::Usage(value) => usage = Some(value),
            Chunk::Finish(Ok(reply)) => {
                //后续删除start
                ctx.tool_parts = parts.take_tool_parts();
                //后续删除end
                ctx.tool_blocks = replies.take_tool_blocks();
                complete_model_reply(ctx, reply, tools);
                //后续删除start
                parts.settle();
                //后续删除end
                replies.complete();
                return Ok(());
            }
            Chunk::Finish(Err(error)) => {
                let failure = finish_error(ctx, error, usage);
                //后续删除start
                parts.fail(&failure.1);
                //后续删除end
                replies.fail(&failure.1);
                return Err(failure);
            }
            _ => {}
        }
    }
    ctx.record_model_usage(true, usage.map(loop_usage).as_ref());
    //后续删除start
    parts.fail("model stream ended without a result");
    //后续删除end
    replies.fail("model stream ended without a result");
    Err((
        LoopErrorReason::HandlerFailed,
        "model stream ended without a result".into(),
    ))
}

/// 记录一个流式分片的类型和规模：内容、推理文本和工具参数只记字符数，不写入日志。
fn log_model_chunk(sequence: i32, chunk: &Chunk) {
    match chunk {
        Chunk::BlockStart(header) => tracing::debug!(
            target: super::LOG_TARGET,
            sequence,
            chunk_type = "block_start",
            attempt_id = header.attempt_id,
            "model_chunk"
        ),
        Chunk::TextDelta { block_index, text } => tracing::debug!(
            target: super::LOG_TARGET,
            sequence,
            chunk_type = "text_delta",
            block_index,
            text_chars = text.chars().count(),
            "model_chunk"
        ),
        Chunk::ReasoningDelta { block_index, delta } => tracing::debug!(
            target: super::LOG_TARGET,
            sequence,
            chunk_type = "reasoning_delta",
            block_index,
            reasoning_chars = match delta {
                ReasoningDelta::Thinking { text, .. } => text.chars().count(),
            },
            "model_chunk"
        ),
        Chunk::ToolCallDelta { block_index, delta } => tracing::debug!(
            target: super::LOG_TARGET,
            sequence,
            chunk_type = "tool_call_delta",
            block_index,
            partial_json_chars = delta.partial_json.chars().count(),
            "model_chunk"
        ),
        Chunk::BlockCompleted { block_index, .. } => tracing::debug!(
            target: super::LOG_TARGET,
            sequence,
            chunk_type = "block_completed",
            block_index,
            "model_chunk"
        ),
        Chunk::Usage(usage) => tracing::debug!(
            target: super::LOG_TARGET,
            sequence,
            chunk_type = "usage",
            input_tokens = usage.input_tokens,
            output_tokens = usage.output_tokens,
            cached_input_tokens = usage.cached_input_tokens,
            "model_chunk"
        ),
        Chunk::Finish(Ok(reply)) => tracing::debug!(
            target: super::LOG_TARGET,
            sequence,
            chunk_type = "finish",
            status = "ok",
            content_blocks = reply.content.len(),
            input_tokens = reply.usage.input_tokens,
            output_tokens = reply.usage.output_tokens,
            "model_chunk"
        ),
        Chunk::Finish(Err(failure)) => tracing::debug!(
            target: super::LOG_TARGET,
            sequence,
            chunk_type = "finish",
            status = "error",
            category = ?failure.category,
            "model_chunk"
        ),
        Chunk::Extension {
            block_index, kind, ..
        } => tracing::debug!(
            target: super::LOG_TARGET,
            sequence,
            chunk_type = "extension",
            block_index = ?block_index,
            kind_chars = kind.chars().count(),
            "model_chunk"
        ),
        _ => tracing::debug!(
            target: super::LOG_TARGET,
            sequence,
            chunk_type = "unknown",
            "model_chunk"
        ),
    }
}

fn complete_model_reply(
    ctx: &mut LoopContext,
    mut reply: model_access_contracts::inference::ModelReply,
    tools: BTreeMap<u32, ContentBlock>,
) {
    ctx.record_model_usage(true, Some(&loop_usage(reply.usage)));
    ctx.payload.turn.model_response = reply
        .content
        .iter()
        .filter_map(|block| match block {
            ContentBlock::Text { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    reply
        .content
        .retain(|block| !matches!(block, ContentBlock::ToolUse { .. }));
    ctx.current_turn.tool_calls = tools
        .into_iter()
        .map(|(index, block)| {
            let index = (index as usize).min(reply.content.len());
            reply.content.insert(index, block.clone());
            block
        })
        .collect();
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
}

impl LoopContext {
    /// 把本轮的模型消息归档到后续请求的历史；有工具调用时，紧随其后归档工具结果消息。
    pub(super) fn remember_model_exchange(&mut self) {
        let content = std::mem::take(&mut self.current_turn.model_content);
        if content.is_empty() {
            return;
        }
        self.model_history.push(AdapterMessage {
            role: Role::Assistant,
            content: MessageContent::Blocks(content),
        });
        // 工具调用和结果在本轮结算后仍会被续推监听器读取，这里只借用，不清空。
        let results = self
            .current_turn
            .tool_calls
            .iter()
            .zip(self.payload.turn.tool_results.iter())
            .map(|(call, result)| ContentBlock::ToolResult {
                tool_use_id: match call {
                    ContentBlock::ToolUse { id, .. } => id.clone(),
                    _ => unreachable!("tool calls only contain ToolUse blocks"),
                },
                content: Some(MessageContent::Text(result_text(result).to_owned())),
                is_error: Some(!matches!(result, ToolResult::Completed(_))),
                cache_control: None,
            })
            .collect::<Vec<_>>();
        if results.is_empty() {
            return;
        }
        self.model_history.push(AdapterMessage {
            role: Role::User,
            content: MessageContent::Blocks(results),
        });
    }
}

/// 已取消的工具调用写入会话、交给模型的固定说明。
///
/// 后半句提示模型：工具可能已经做了一部分（例如文件写了一半），结果未知。
pub(super) const CANCELLED_RESULT_TEXT: &str =
    "The tool call was cancelled by the user before it completed. Any partial effects are unknown.";

/// 把工具结果转成可以交给模型、也可以写入会话的文字。
/// 结果带文字时原样返回；取消按 [`CANCELLED_RESULT_TEXT`] 返回，跳过和结果未知按固定说明返回。
pub(super) fn result_text(result: &ToolResult) -> &str {
    match result {
        ToolResult::Completed(text) | ToolResult::Failed(text) | ToolResult::Rejected(text) => text,
        ToolResult::Cancelled => CANCELLED_RESULT_TEXT,
        ToolResult::Skipped => "tool call skipped",
        ToolResult::OutcomeUnknown => "tool outcome unknown",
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
    (reason, failure.public_code().into())
}
