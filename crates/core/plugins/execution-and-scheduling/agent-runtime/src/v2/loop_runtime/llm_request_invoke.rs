use super::{
    LoopContext, LoopEngine,
    llm::{ContentSlot, LlmOutcome, LlmRequest, LlmRequestState, LlmRequestSummary},
    reply_events_invoke::{ReplyEventEmitter, ReplyModel},
    session_append_invoke::{SESSION_SERVICE_REQUIRED, append_completed_block, session_service},
};
use agent_runtime_contracts::execution_and_scheduling::{
    LoopErrorReason, LoopInput, ToolResult, UsageSummary,
};
use agent_runtime_contracts::services::execution_and_scheduling::events as ev;
use context_management_contracts::session::service::SessionService;
use cordis_plugin_sdk::{Event as _, ServiceLookupError, ServiceRef};
use core_contracts::{
    CallContext, ErrorCategory, ModelFailureDetail, ModelRef, RequestId, SubjectId, TraceId,
};
use futures_util::StreamExt;
use model_access_contracts::{
    LlmRuntimeService,
    inference::{
        AdapterCall, CallControls, CallPurpose, Chunk, ContentBlock, CoreError, LlmRuntimeApi,
        ModelTargetOptions, ModelUsage, PrepareCallOptions, ReasoningDelta,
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
        // 会话服务是必需依赖：没有宿主上下文时模型回复无处写入，请求上下文的装配也会先失败。
        let Some(plugin_ctx) = &self.plugin_ctx else {
            return Err((
                LoopErrorReason::HandlerFailed,
                SESSION_SERVICE_REQUIRED.to_owned(),
            ));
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
        // Park only after context assembly and before a billable invocation.
        use crate::v2::runtime::recovery::{ModelPermit, model_permit};
        self.stage_turn(ctx);
        match model_permit(plugin_ctx, &ctx.input, ctx.internal.recovery_attempt).await {
            Ok(ModelPermit::Dispatch) => {}
            Ok(ModelPermit::Suspended) => {
                ctx.internal.handed_off = true;
                ctx.request_stop("host_handoff");
                return Ok(());
            }
            Ok(ModelPermit::Cancelled) => return Ok(()),
            Err(_) => {
                return Err((
                    LoopErrorReason::HandlerFailed,
                    "model request lost its execution permit".to_owned(),
                ));
            }
        }
        let request_id = ctx.turn().llm.request.request_id().cloned();
        let mut context = call_context(&ctx.input, request_id);
        let routes = core_runtime_services::llm::SessionModelRoutes::resolve(
            plugin_ctx.context(),
            &mut context,
        )
        .map_err(prepare_error)?;
        let fallback = configured_model(&ctx.input).map_or(
            core_runtime_services::llm::SessionModelFallback::Initial,
            core_runtime_services::llm::SessionModelFallback::Selected,
        );
        service
            .call_async(|service, _| async move {
                let api = service
                    .bind(context.clone(), routes.as_ref())
                    .map_err(prepare_error)?;
                let model = reply_model(&ctx.input);
                let mut parts = ReplyEventEmitter::new(
                    plugin_ctx,
                    ctx.input.session_id.clone(),
                    ctx.input.run_id.clone(),
                    ctx.turn().summary.turn_id.clone(),
                    model,
                );
                fallback
                    .scope(
                        &context,
                        request_model(ctx, api.as_ref(), &sessions, &mut parts, self),
                    )
                    .await
            })
            .await
            .map_err(|error| (LoopErrorReason::HandlerFailed, error.to_string()))?
    }
}

/// 模型调用的上下文：以本次 Run 标识请求，带上会话和取消信号，不属于任何轮次。
pub(super) fn call_context(input: &LoopInput, request_id: Option<RequestId>) -> CallContext {
    let run_id = input.run_id.to_string();
    let mut context = CallContext::new(
        request_id.unwrap_or_else(|| RequestId::new(run_id.clone())),
        TraceId::new(run_id),
        Instant::now() + MODEL_CALL_TIMEOUT,
        SubjectId::from(crate::PLUGIN_ID),
    );
    context.session_id = Some(input.session_id.clone());
    context.cancellation_token = input.cancellation.clone();
    // 与工具调用同一口径：工具策略关闭后台能力时（后台与 fork 子代理），调用不得转后台。
    context.allow_background = super::allow_background(input);
    context
}

/// 本次运行指定的模型和模式，写进模型回复事件；没有指定时相应字段为空。
fn reply_model(input: &LoopInput) -> ReplyModel {
    let selected = configured_model(input);
    ReplyModel {
        provider_id: selected
            .as_ref()
            .and_then(|selected| selected.provider_id.clone())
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
    let selected = input.agent_context.presenter.model.as_ref()?;
    if selected.provider.trim().is_empty() || selected.model.trim().is_empty() {
        return None;
    }
    Some(ModelRef {
        provider_id: Some(selected.provider.clone()),
        model_id: selected.model.clone(),
    })
}

async fn request_model(
    ctx: &mut LoopContext,
    model: &dyn LlmRuntimeApi,
    sessions: &ServiceRef<SessionService>,
    parts: &mut ReplyEventEmitter<'_>,
    engine: &LoopEngine,
) -> Result<(), (LoopErrorReason, String)> {
    let Some(request) = take_prepared_llm_request(ctx) else {
        return Err((
            LoopErrorReason::InvalidRequest,
            "missing model request context".into(),
        ));
    };
    let request = apply_llm_request_pre_waterfall(ctx, engine, request).await?;
    let LlmRequest {
        request_id,
        model: selected,
        system_prompt,
        messages,
        tools,
        options,
        query_source,
    } = request;
    let mut metadata = model_access_contracts::inference::CallMetadata::default();
    metadata.query_source = Some(query_source);
    // 模型请求的 hook 载荷带上实例与会话标识：订阅方据此把输出直接归到所属会话。
    metadata.agent_id = Some(ctx.payload.agent_context.agent_id.as_str().to_owned());
    metadata.session_id = Some(ctx.input.session_id.as_str().to_owned());
    let signal = ctx.control.cancellation.clone();
    let request = AdapterCall {
        messages,
        system: system_prompt,
        tools,
        metadata,
        signal: signal.clone(),
        purpose: CallPurpose::Primary,
        budget: None,
        task_budget: None,
    };
    let target = selected.map(|selected| ModelTargetOptions {
        route: selected.provider_id,
        model_id: Some(selected.model_id),
    });
    let controls = options.max_output_tokens.map(|limit| {
        let mut controls = CallControls::default();
        controls.max_output_tokens_override = Some(u32::try_from(limit).unwrap_or(u32::MAX));
        controls
    });
    let options =
        (target.is_some() || controls.is_some()).then_some(PrepareCallOptions { target, controls });
    ctx.turn_mut().llm.request = LlmRequestState::Submitted(LlmRequestSummary { request_id });
    let prepared = match model.prepare_call(options, Some(signal)).await {
        Ok(prepared) => prepared,
        Err(error) => return Err(prepare_error(error)),
    };
    let mut chunks = prepared.stream(request);
    let session_id = ctx.input.session_id.clone();
    let mut content: Vec<ContentSlot> = Vec::new();
    let mut calls = ToolCalls::default();
    let mut usage = None;
    // 最近一个已完成、还没写回会话的内容块，连同它所属回复的消息标识。回复的 usage 要等流
    // 结束才到，把最后一个块留到 `Finish` 时和它一起写：本次回复只有一条消息带用量。
    // 记住消息标识是因为重试会让下一次尝试换一个标识，缓冲的块仍属于上一次尝试。
    let mut pending: Option<(String, ContentBlock)> = None;
    let mut attempt = None;
    let print_chunks = super::log::model_chunk_logging_enabled();
    let mut chunk_sequence = 0i32;
    while let Some(chunk) = chunks.next().await {
        if print_chunks {
            chunk_sequence += 1i32;
            log_model_chunk(chunk_sequence, &chunk);
        }
        if let Chunk::BlockCompleted { block, .. } = &chunk {
            match calls.record(block) {
                Ok(true) => {}
                Ok(false) => continue,
                Err(error) => {
                    ctx.record_model_usage(true, usage.map(loop_usage).as_ref());
                    ctx.request_stop("ambiguous_tool_call");
                    return Err(error);
                }
            }
        }
        parts.on_chunk(&chunk).await;
        // 等待展示钩子后重新检查取消状态，避免提交已取消的回复。
        if ctx.is_cancelled() {
            record_cancelled_llm_call(ctx, content_blocks(std::mem::take(&mut content)), usage);
            // 公开回复事件用明确的 abort 收尾；内部诊断仍保留精确的取消位置。
            tracing::debug!(
                target: super::LOG_TARGET,
                session_id = %ctx.input.session_id,
                run_id = %ctx.run_id(),
                "model stream cancelled before publication completed"
            );
            parts.abort();
            return Err((
                LoopErrorReason::Cancelled,
                "model stream cancelled before publication completed".into(),
            ));
        }
        match chunk {
            Chunk::Start(header) if attempt != Some(header.attempt_id) => {
                attempt = Some(header.attempt_id);
                content.clear();
                calls = ToolCalls::default();
                usage = None;
                // 上一次尝试没有等到结果，它的块在这里收尾，不带用量。
                write_block(
                    sessions,
                    &session_id,
                    &mut pending,
                    None,
                    parts.model_identity(),
                )
                .await?;
            }
            Chunk::BlockCompleted { block_index, block } => {
                // 先落盘上一个块：只有本次回复的最后一个块才带 usage。
                write_block(
                    sessions,
                    &session_id,
                    &mut pending,
                    None,
                    parts.model_identity(),
                )
                .await?;
                content.push(ContentSlot {
                    index: block_index,
                    block: block.clone(),
                });
                pending = Some((parts.message_id().to_owned(), block));
            }
            Chunk::Usage(value) => usage = Some(value),
            Chunk::Finish(Ok(reply)) => {
                // A terminal array is dense, while a stream can reserve
                // sparse indexes for optional text and reasoning. Only the
                // call identity determines whether this tool was persisted.
                let mut last = content.iter().map(|slot| slot.index).max();
                let mut merged = content_blocks(content);
                let tail = match calls.missing(&merged, &reply.content) {
                    Ok(tail) => tail,
                    Err(error) => {
                        ctx.record_model_usage(true, Some(&loop_usage(reply.usage)));
                        ctx.request_stop("ambiguous_tool_call");
                        return Err(error);
                    }
                };
                for block in tail {
                    let index = match last {
                        None => 0,
                        Some(index) => index.checked_add(1).ok_or_else(|| {
                            (
                                LoopErrorReason::InvalidRequest,
                                "no free model block index".into(),
                            )
                        })?,
                    };
                    last = Some(index);
                    write_block(
                        sessions,
                        &session_id,
                        &mut pending,
                        None,
                        parts.model_identity(),
                    )
                    .await?;
                    parts.block_completed(index, block);
                    merged.push(block.clone());
                    pending = Some((parts.message_id().to_owned(), block.clone()));
                }
                let locations = parts.take_tool_blocks();
                write_block(
                    sessions,
                    &session_id,
                    &mut pending,
                    Some(reply.usage),
                    parts.model_identity(),
                )
                .await?;
                complete_llm_call(ctx, reply, merged, &locations);
                parts.complete();
                return Ok(());
            }
            Chunk::Finish(Err(error)) => {
                write_block(
                    sessions,
                    &session_id,
                    &mut pending,
                    None,
                    parts.model_identity(),
                )
                .await?;
                let failure = error.into_kernel_failure();
                let known_usage = failure.usage.or(usage);
                let outcome = LlmOutcome::failed(
                    content_blocks(std::mem::take(&mut content)),
                    known_usage,
                    failure.category,
                );
                record_failed_llm_call(ctx, outcome);
                let failure = finish_reason(ctx, &failure);
                parts.fail(&failure.1);
                return Err(failure);
            }
            _ => {}
        }
    }
    write_block(
        sessions,
        &session_id,
        &mut pending,
        None,
        parts.model_identity(),
    )
    .await?;
    record_failed_llm_call(
        ctx,
        LlmOutcome::failed(
            content_blocks(std::mem::take(&mut content)),
            usage,
            ErrorCategory::Internal,
        ),
    );
    parts.fail("model stream ended without a result");
    Err((
        LoopErrorReason::HandlerFailed,
        "model stream ended without a result".into(),
    ))
}

/// 取走缓冲的内容块并写回会话，`usage` 只在本次回复的最后一个块上给出。
///
/// 缓冲为空（没有待写内容块，或该块不需要落盘）时什么也不做。
async fn write_block(
    sessions: &ServiceRef<SessionService>,
    session_id: &context_management_contracts::SessionId,
    pending: &mut Option<(String, ContentBlock)>,
    usage: Option<ModelUsage>,
    (provider_id, model_id): (&str, &str),
) -> Result<(), (LoopErrorReason, String)> {
    let Some((message_id, block)) = pending.take() else {
        return Ok(());
    };
    append_completed_block(
        sessions,
        session_id,
        &message_id,
        &block,
        usage,
        (provider_id, model_id),
    )
    .await
    .map_err(|error| (LoopErrorReason::HandlerFailed, error))
}

/// 记录一个流式分片的类型和规模：内容、推理文本和工具参数只记字符数，不写入日志。
fn log_model_chunk(sequence: i32, chunk: &Chunk) {
    match chunk {
        Chunk::Start(header) => tracing::debug!(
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

#[derive(Default)]
struct ToolCalls(BTreeMap<String, (String, serde_json::Value)>);

impl ToolCalls {
    // Streaming text remains authoritative. Count occurrences by kind rather
    // than content so identical paragraphs still occupy distinct slots.
    fn missing<'a>(
        &mut self,
        stream: &[ContentBlock],
        reply: &'a [ContentBlock],
    ) -> Result<Vec<&'a ContentBlock>, (LoopErrorReason, String)> {
        let mut counts = std::collections::HashMap::new();
        for block in stream {
            *counts
                .entry(std::mem::discriminant(block))
                .or_insert(0usize) += 1;
        }
        let mut tail = Vec::new();
        for block in reply {
            if matches!(block, ContentBlock::ToolUse { .. }) {
                if self.record(block)? {
                    tail.push(block);
                }
            } else if let Some(n) = counts
                .get_mut(&std::mem::discriminant(block))
                .filter(|n| **n > 0)
            {
                *n -= 1;
            } else {
                tail.push(block);
            }
        }
        Ok(tail)
    }

    fn record(&mut self, block: &ContentBlock) -> Result<bool, (LoopErrorReason, String)> {
        let ContentBlock::ToolUse {
            id, name, input, ..
        } = block
        else {
            return Ok(true);
        };
        if let Some((expected, arguments)) = self.0.get(id) {
            if name != expected || input != arguments {
                return Err((
                    LoopErrorReason::InvalidRequest,
                    "conflicting model tool call ID".into(),
                ));
            }
            return Ok(false);
        }
        self.0.insert(id.clone(), (name.clone(), input.clone()));
        Ok(true)
    }
}

/// 按位置顺序取出流式过程中收集的内容块。
fn content_blocks(mut slots: Vec<ContentSlot>) -> Vec<ContentBlock> {
    slots.sort_by_key(|slot| slot.index);
    slots.into_iter().map(|slot| slot.block).collect()
}

/// 记录模型调用成功结束：用量归集，构造工具批次并补上内容块位置，保存回复正文。
fn complete_llm_call(
    ctx: &mut LoopContext,
    reply: model_access_contracts::inference::ModelReply,
    content: Vec<ContentBlock>,
    locations: &BTreeMap<String, ev::BlockLocation>,
) {
    ctx.record_model_usage(true, Some(&loop_usage(reply.usage)));
    // 内容以流式过程中逐个完成的内容块为准，它们与会话里写入的一致。终态回复里
    // 还有、而流式过程没有给出的块补在后面，不重复已有内容。
    let outcome = LlmOutcome::completed(content, reply.usage);
    let turn = ctx.turn_mut();
    turn.tools = outcome.tool_batch();
    turn.tools.set_locations(locations);
    turn.llm.outcome = Some(outcome);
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
        ToolResult::Completed(data) => &data.content,
        ToolResult::Failed { detail, .. } | ToolResult::Rejected { reason: detail, .. } => detail,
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

fn finish_reason(
    ctx: &LoopContext,
    failure: &core_contracts::ModelFailure,
) -> (LoopErrorReason, String) {
    // 上下文超限在归一后的错误类别里没有对应取值，按模型给出的细节判断；其余失败原因
    // 取自本轮已经记录的模型结局，避免同一处失败有两份分类。
    let reason = if failure.detail() == Some(ModelFailureDetail::ContextWindowExceeded) {
        Some(LoopErrorReason::ContextLimitExceeded)
    } else {
        ctx.turn()
            .llm
            .outcome
            .as_ref()
            .and_then(LlmOutcome::failure_reason)
    }
    .unwrap_or(LoopErrorReason::HandlerFailed);
    (reason, failure.public_code().into())
}

/// 模型请求提交前发布 waterfall；没有订阅方时保持原请求。
async fn apply_llm_request_pre_waterfall(
    ctx: &LoopContext,
    engine: &LoopEngine,
    request: LlmRequest,
) -> Result<LlmRequest, (LoopErrorReason, String)> {
    let Some(plugin_ctx) = engine.plugin_ctx.as_ref() else {
        return Ok(request);
    };
    let args = ev::LoopLlmRequestPreArgs {
        session_id: ctx.input.session_id.clone(),
        run_id: ctx.run_id().clone(),
        turn_id: ctx.turn().summary.turn_id.clone(),
        request: ev::LoopLlmRequestView {
            request_id: request.request_id.clone(),
            query_source: request.query_source.clone(),
            model: request.model.clone(),
            system_prompt: request.system_prompt.clone(),
            messages: request.messages.clone(),
            tools: request.tools.clone(),
            options: ev::LoopLlmOptions {
                max_output_tokens: request.options.max_output_tokens,
            },
        },
    };
    let started = Instant::now();
    tracing::debug!(
        target: super::LOG_TARGET,
        waterfall = ev::LoopLlmRequestPreWaterfall::NAME,
        run_id = %ctx.run_id(),
        turn_id = %ctx.turn().summary.turn_id,
        "loop_waterfall_started"
    );
    let output = plugin_ctx
        .waterfall::<ev::LoopLlmRequestPreWaterfall, _, _>(args, |args| async move {
            Ok(ev::LoopLlmRequestPreOutput {
                abort: false,
                error: None,
                request: Some(args.request),
            })
        })
        .await
        .map_err(|error| {
            tracing::debug!(
                target: super::LOG_TARGET,
                waterfall = ev::LoopLlmRequestPreWaterfall::NAME,
                run_id = %ctx.run_id(),
                turn_id = %ctx.turn().summary.turn_id,
                elapsed_ms = started.elapsed().as_millis() as u64,
                "loop_waterfall_failed"
            );
            (LoopErrorReason::BeforeHook, error.to_string())
        })?;
    tracing::debug!(
        target: super::LOG_TARGET,
        waterfall = ev::LoopLlmRequestPreWaterfall::NAME,
        run_id = %ctx.run_id(),
        turn_id = %ctx.turn().summary.turn_id,
        elapsed_ms = started.elapsed().as_millis() as u64,
        "loop_waterfall_completed"
    );
    if let Some(message) = output.error {
        return Err((LoopErrorReason::BeforeHook, message));
    }
    if output.abort {
        return Err((LoopErrorReason::Cancelled, "model request aborted".into()));
    }
    let mut request = request;
    if let Some(modified) = output.request {
        if modified.request_id != request.request_id
            || modified.query_source != request.query_source
            || modified.model != request.model
        {
            return Err((
                LoopErrorReason::BeforeHook,
                "model request identity, source and model cannot be changed".into(),
            ));
        }
        request.system_prompt = modified.system_prompt;
        request.messages = modified.messages;
        request.tools = modified.tools;
        request.options = super::llm::LlmOptions {
            max_output_tokens: modified.options.max_output_tokens,
        };
    }
    Ok(request)
}

fn take_prepared_llm_request(ctx: &mut LoopContext) -> Option<LlmRequest> {
    let request = std::mem::replace(&mut ctx.turn_mut().llm.request, LlmRequestState::Unprepared);
    match request {
        LlmRequestState::Prepared(request) => Some(request),
        other => {
            ctx.turn_mut().llm.request = other;
            None
        }
    }
}

/// 记录失败的模型调用：归集用量，保留结束前已经完成的内容块。
fn record_failed_llm_call(ctx: &mut LoopContext, outcome: LlmOutcome) {
    ctx.record_model_usage(true, outcome.usage.map(loop_usage).as_ref());
    ctx.turn_mut().llm.outcome = Some(outcome);
}

/// 记录被取消的模型调用：归集用量，保留取消前已经完成的内容块。
fn record_cancelled_llm_call(
    ctx: &mut LoopContext,
    content: Vec<ContentBlock>,
    usage: Option<ModelUsage>,
) {
    let outcome = LlmOutcome::cancelled(content, usage);
    ctx.record_model_usage(true, outcome.usage.map(loop_usage).as_ref());
    ctx.turn_mut().llm.outcome = Some(outcome);
}

#[cfg(test)]
#[path = "../../../tests/unit/v2/loop_runtime/llm_request_invoke.rs"]
mod tests;
