//! compact-llm：CompactEngine 插槽实现。
//!
//! 引擎只经 compact 的 `CompactEngine` 插槽调度：读取同一修订的请求快照、按全量/部分
//! 方向构建压缩提示词并调用模型生成摘要。提交压缩边界、校验与事件发布归
//! compact 主流程，本模块不直接改写会话。
//!
//! TODO(compact-llm): 临时不走设计中的 fork 子 agent 摘要路径，改为直连
//! `LlmRuntimeService` 的 `Compaction` 用途调用；subagent 落地后替换
//! `RuntimeSummaryClient`，保留同一 `SummaryClient` 边界，使引擎主体与测试不受影响。
//! NOTE(design): 设计 `AR-LLM-F04/F05` 的恢复预算（按预算恢复被引用文件/skill/plan 内容）与
//! `AR-LLM-F06` 的压缩编排附加行为（plan/planMode/skillListing/deferredTools/agentListing/
//! mcpInstructions 六类附件压缩后重声明、session start hooks）当前均未实现，本引擎只产摘要正文。
//! 它们依赖设计中的 fork 子 agent 摘要路径与六类附件提供方：本仓附件域目前只有 `skill_listing`
//! （且为请求级静态段），其余五类提供方不存在，不能在本 crate 内凑出等价实现；session start hooks
//! 属 hook 侧（`hook-management` / `ecosystem-compatibility`）。
//! 依据：`详细设计-内核-上下文-上下文管理-压缩.md` AR-LLM-F04/F05/F06（第 503-505 行）与
//! sr.compact-llm.post_compact_restore_and_dedup（第 549 行起）。
//! 引擎不感知预备摘要：预备摘要由 `compact-prepare` 在 `pre/compact` 上拦截交付，命中后
//! 主流程直接提交该结果、不再调用本引擎。因此交付时不存在 pass 2 开销，引擎内也不需要
//! 租约查询或「命中跳 pass 2」的分支；引擎每次运行就是一次完整生成（pass 1 + pass 2）。

use std::num::NonZeroU32;
use std::sync::Arc;
use std::time::{Duration, Instant};

use context_management_contracts::BoxFuture;
use context_management_contracts::context::RequestContext;
use context_management_contracts::session::MessageId;
use context_management_contracts::session_management::compact::{
    CompactDirection, CompactEngine, CompactError, CompactStrategy, CompactSummary, CompactTrigger,
};
use cordis_plugin_sdk::PluginRunContext;
use core_contracts::{
    CallContext, CancellationToken, ErrorCategory, ModelRef, RequestId, SubjectId, TraceId,
};
use futures_util::StreamExt;
use futures_util::future::Either;
use model_access_contracts::{
    LlmRuntimeService,
    inference::{
        AdapterCall, AdapterMessage, CallBudget, CallControls, CallMetadata, CallPurpose, Chunk,
        ContentBlock, MessageContent, ModelTargetOptions, PrepareCallOptions, Role, SystemBlock,
    },
};
use uuid::Uuid;

use super::prompt;
use super::prompt::RecoveryPhase;
#[cfg(test)]
use super::timing::CompactTimingRecord;
use super::timing::{CompactTiming, CompactTimingHandle};

const LOG_TARGET: &str = "codeagent_compact_llm";
/// 摘要请求的最大输出 token（设计 `ARGS_MAX_OUTPUT_TOKENS_FOR_SUMMARY` 默认 20000）。
const SUMMARY_MAX_OUTPUT_TOKENS: u64 = 20_000;
/// 单次摘要模型调用的最长等待时间。
const SUMMARY_MODEL_TIMEOUT: Duration = Duration::from_secs(300);
/// 模型把错误文案当作正文返回时的前缀（与 API 错误文案约定一致）。
const API_ERROR_PREFIX: &str = "API Error";
/// pass 2 取最近多少轮真实用户查询做交互轨迹；0 表示关闭（与设计
/// `RECENT_INTERACTION_TRACE_ROUNDS` 一致）。
const RECENT_INTERACTION_TRACE_ROUNDS: usize = 3;

/// 摘要生成端口：生产实现走模型运行时，测试可注入确定性假件。
pub(crate) trait SummaryClient: Send + Sync {
    fn summarize<'a>(
        &'a self,
        session_id: &'a core_contracts::SessionId,
        model: &'a ModelRef,
        system_prompt: &'a str,
        transcript: &'a str,
    ) -> BoxFuture<'a, Result<CompactSummary, CompactError>>;
}

/// 摘要引擎：持有模型客户端与进程级计时缓冲。
pub struct CompactLlm {
    client: Arc<dyn SummaryClient>,
    timing: Arc<CompactTiming>,
}

impl CompactLlm {
    /// 由当前 Cordis 代次构造引擎；模型运行时在调用时按需解析。
    pub fn new(run: PluginRunContext) -> Self {
        Self::with_parts(
            Arc::new(RuntimeSummaryClient { run }),
            Arc::new(CompactTiming::default()),
        )
    }

    #[cfg(test)]
    pub(crate) fn with_client(client: Arc<dyn SummaryClient>) -> Self {
        Self::with_parts(client, Arc::new(CompactTiming::default()))
    }

    fn with_parts(client: Arc<dyn SummaryClient>, timing: Arc<CompactTiming>) -> Self {
        Self { client, timing }
    }

    #[cfg(test)]
    pub(crate) fn recent_timing_records(&self) -> Vec<CompactTimingRecord> {
        self.timing.recent_records()
    }

    async fn summarize_once(
        &self,
        session_id: &core_contracts::SessionId,
        model: &ModelRef,
        system_prompt: &str,
        transcript: &str,
    ) -> Result<CompactSummary, CompactError> {
        match self
            .client
            .summarize(session_id, model, system_prompt, transcript)
            .await
        {
            Ok(reply) => Ok(CompactSummary {
                text: validate_summary(&reply.text)?,
                output_tokens: reply.output_tokens,
            }),
            Err(error) => Err(error),
        }
    }

    /// pass 2：最近 `RECENT_INTERACTION_TRACE_ROUNDS` 轮用户查询的交互轨迹。
    ///
    /// 与 pass 1 并发跑；prompt too long、模型报错或正文为空都只降级为「没有第 12 节」，
    /// 不影响 pass 1 已经产出的摘要。pass 1 失败时本次调用不再被等待，随 future 一起丢弃。
    async fn recent_trace(
        &self,
        session_id: &core_contracts::SessionId,
        model: &ModelRef,
        plan: &PromptPlan,
    ) -> Option<(String, u64)> {
        let window = recent_user_query_window(&plan.messages, RECENT_INTERACTION_TRACE_ROUNDS)?;
        let transcript = prompt::build_trace_transcript(&plan.messages[window]);
        if transcript.trim().is_empty() {
            return None;
        }
        let instructions = prompt::trace_prompt(plan.instructions.as_deref());
        let reply = self
            .client
            .summarize(session_id, model, &instructions, &transcript)
            .await
            .ok()?;
        let trace = prompt::extract_raw_summary(&reply.text);
        (!trace.trim().is_empty()).then_some((trace, reply.output_tokens))
    }
}

/// 一次压缩所需的提示词快照；消息范围由 compact 主流程按请求上下文裁剪。
struct PromptPlan {
    messages: Vec<AdapterMessage>,
    direction: Option<CompactDirection>,
    instructions: Option<String>,
    summary_instructions: String,
    transcript: String,
    strategy: CompactStrategy,
}

impl PromptPlan {
    fn build(
        request: &RequestContext,
        instructions: Option<String>,
        direction: Option<CompactDirection>,
    ) -> Result<Self, CompactError> {
        let messages = request.messages.clone();
        // 只要摘要段里有消息就能压：部分压缩的 UpTo 在 pivot 前一侧只剩 1 条时同样成立。
        if messages.is_empty() {
            return Err(CompactError::NotEnoughMessages);
        }
        // compact 主流程已按 direction 切好 RequestContext.messages；这里只消费切好的快照。
        let (summary_instructions, transcript) = prompt::build_messages(
            &request.system,
            &messages,
            instructions.as_deref(),
            direction,
        );
        let strategy = if direction.is_some() {
            CompactStrategy::Partial
        } else {
            CompactStrategy::Auto
        };
        Ok(Self {
            messages,
            direction,
            instructions,
            summary_instructions,
            transcript,
            strategy,
        })
    }
}

impl CompactLlm {
    /// 执行一次摘要并按 PTL 两阶段恢复；返回最终结果和最后一次尝试的耗时。
    async fn generate_with_recovery(
        &self,
        session_id: &core_contracts::SessionId,
        model: &ModelRef,
        system: &[SystemBlock],
        plan: &PromptPlan,
        handle: &mut CompactTimingHandle,
    ) -> (Result<CompactSummary, CompactError>, u64) {
        let mut summary_instructions = plan.summary_instructions.clone();
        let mut transcript = plan.transcript.clone();
        let mut attempt_started = Instant::now();
        let mut outcome = self
            .summarize_once(session_id, model, &summary_instructions, &transcript)
            .await;
        for phase in [
            RecoveryPhase::TrimToolResults,
            RecoveryPhase::DropCurrentTurn,
        ] {
            if !matches!(outcome, Err(CompactError::PromptTooLong)) {
                break;
            }
            let Some((next_instructions, next_transcript)) = prompt::build_recovery_messages(
                system,
                &plan.messages,
                plan.instructions.as_deref(),
                plan.direction,
                phase,
            ) else {
                // 无可再裁内容：这一阶段既不进 CompactTiming 也不重试，留一条 debug 说明原因。
                agent_telemetry::event!(
                    Debug,
                    "compact_llm_prompt_too_long_recovery_unavailable",
                    session_id = &session_id,
                );
                tracing::debug!(
                    target: LOG_TARGET,
                    session_id = %session_id,
                    phase = recovery_phase_name(phase),
                    "error.type" = "prompt_too_long",
                    "compact_llm_prompt_too_long_recovery_unavailable"
                );
                break;
            };
            self.timing.record_step(
                handle,
                recovery_step_name(phase),
                attempt_started.elapsed().as_millis() as u64,
                true,
            );
            summary_instructions = next_instructions;
            transcript = next_transcript;
            attempt_started = Instant::now();
            outcome = self
                .summarize_once(session_id, model, &summary_instructions, &transcript)
                .await;
        }
        (outcome, attempt_started.elapsed().as_millis() as u64)
    }
}

impl CompactEngine for CompactLlm {
    fn compact<'a>(
        &'a self,
        session_id: &'a core_contracts::SessionId,
        request: &'a RequestContext,
        instructions: Option<String>,
        direction: Option<CompactDirection>,
        message_id: Option<MessageId>,
    ) -> BoxFuture<'a, Result<CompactSummary, CompactError>> {
        Box::pin(async move {
            // 部分压缩的区间已由 compact 主流程切好，引擎不需要再解释消息 ID。
            let _ = message_id;
            let plan = PromptPlan::build(request, instructions, direction)?;
            // 引擎不知道触发来源（契约只传方向）；计时维度按手动入口记录，仅作诊断。
            let mut handle = self.timing.start(plan.strategy, CompactTrigger::Manual);
            // pass 1（1-11 节）与 pass 2（第 12 节轨迹）并发。第 12 节只附着在成功的摘要上，
            // 所以 pass 1 失败后不再等待轨迹调用：立即返回并丢弃它，避免一次已经失败的压缩
            // 继续占到轨迹调用的超时才向调用方报告失败。
            let trace_started = Instant::now();
            let ((outcome, elapsed), trace) = match futures_util::future::select(
                Box::pin(self.generate_with_recovery(
                    session_id,
                    &request.model,
                    &request.system,
                    &plan,
                    &mut handle,
                )),
                Box::pin(self.recent_trace(session_id, &request.model, &plan)),
            )
            .await
            {
                Either::Left(((outcome, elapsed), remaining_trace)) => match outcome {
                    Err(error) => {
                        agent_telemetry::event!(
                            Info,
                            "compact_llm_trace_abandoned",
                            session_id = &session_id,
                        );
                        tracing::info!(
                            target: LOG_TARGET,
                            session_id = %session_id,
                            waited_ms = elapsed_ms(trace_started),
                            "compact_llm_trace_abandoned"
                        );
                        ((Err(error), elapsed), None)
                    }
                    Ok(summary) => {
                        let trace = remaining_trace.await;
                        log_trace(session_id, trace_started, &trace);
                        ((Ok(summary), elapsed), trace)
                    }
                },
                Either::Right((trace, remaining_summary)) => {
                    log_trace(session_id, trace_started, &trace);
                    (remaining_summary.await, trace)
                }
            };
            self.timing
                .record_step(&mut handle, "llm_summary", elapsed, outcome.is_ok());
            self.timing.end(handle);
            let outcome = outcome.map(|summary| match trace {
                Some((trace, trace_tokens)) => CompactSummary {
                    text: prompt::merge_trace(&summary.text, &trace),
                    output_tokens: summary.output_tokens.saturating_add(trace_tokens),
                },
                None => summary,
            });
            log_summary(session_id, &outcome);
            outcome
        })
    }
}

/// 最近 `rounds` 轮真实用户查询的窗口；不足 `rounds` 轮时从第一条查询开始。
///
/// 工具结果同样以 user 角色回灌，因此只把「带正文、且不含工具结果块」的用户消息算作查询。
fn recent_user_query_window(
    messages: &[AdapterMessage],
    rounds: usize,
) -> Option<std::ops::Range<usize>> {
    if rounds == 0 {
        return None;
    }
    let mut seen = 0usize;
    let mut first = None;
    for (index, message) in messages.iter().enumerate().rev() {
        if !is_user_query(message) {
            continue;
        }
        seen += 1;
        first = Some(index);
        if seen == rounds {
            return Some(index..messages.len());
        }
    }
    first.map(|start| start..messages.len())
}

/// 该消息是不是一次真实的用户查询（有正文、且不是工具结果回灌）。
fn is_user_query(message: &AdapterMessage) -> bool {
    if message.role != Role::User {
        return false;
    }
    match &message.content {
        MessageContent::Text(text) => !text.trim().is_empty(),
        MessageContent::Blocks(blocks) => {
            let mut has_text = false;
            for block in blocks {
                match block {
                    ContentBlock::Text { text, .. } => has_text |= !text.trim().is_empty(),
                    ContentBlock::ToolResult { .. } => return false,
                    _ => {}
                }
            }
            has_text
        }
    }
}

fn recovery_step_name(phase: RecoveryPhase) -> &'static str {
    match phase {
        RecoveryPhase::TrimToolResults => "ptl_recovery_trim_tool_results",
        RecoveryPhase::DropCurrentTurn => "ptl_recovery_drop_current_turn",
    }
}

/// 恢复阶段名：日志里用不含前缀的稳定标识。
fn recovery_phase_name(phase: RecoveryPhase) -> &'static str {
    match phase {
        RecoveryPhase::TrimToolResults => "trim_tool_results",
        RecoveryPhase::DropCurrentTurn => "drop_current_turn",
    }
}

fn log_summary(
    session_id: &core_contracts::SessionId,
    outcome: &Result<CompactSummary, CompactError>,
) {
    match outcome {
        Ok(reply) => {
            agent_telemetry::event!(
                Info,
                "compact_llm_summary_generated",
                session_id = &session_id,
            );
            tracing::info!(
                target: LOG_TARGET,
                session_id = %session_id,
                summary_chars = reply.text.chars().count(),
                output_tokens = reply.output_tokens,
                "compact_llm_summary_generated"
            )
        }
        Err(error) => {
            agent_telemetry::event!(Warn, "compact_llm_summary_failed", session_id = &session_id);
            tracing::warn!(
                target: LOG_TARGET,
                session_id = %session_id,
                "error.type" = crate::codeagent::compact::compact_error_kind(error),
                "compact_llm_summary_failed"
            )
        }
    }
}

/// 第 12 节轨迹调用结束（或先于摘要结束）时记录耗时；降级（`None`）不是失败。
fn log_trace(
    session_id: &core_contracts::SessionId,
    started: Instant,
    trace: &Option<(String, u64)>,
) {
    agent_telemetry::event!(Info, "compact_llm_trace_finished", session_id = &session_id);
    tracing::info!(
        target: LOG_TARGET,
        session_id = %session_id,
        elapsed_ms = elapsed_ms(started),
        has_trace = trace.is_some(),
        "compact_llm_trace_finished"
    );
}

/// 摘要正文校验：空正文或模型把 API 错误文案当正文返回都按引擎失败处理。
fn validate_summary(raw: &str) -> Result<String, CompactError> {
    let summary = prompt::extract_raw_summary(raw);
    let summary = summary.trim();
    if summary.is_empty() {
        return Err(CompactError::Engine(
            "summary model returned no text; the model may have exhausted its output budget"
                .to_owned(),
        ));
    }
    if summary.starts_with(API_ERROR_PREFIX)
        || summary.starts_with(&format!("Please run /login · {API_ERROR_PREFIX}"))
    {
        // 不把模型返回的错误文案带进日志/错误链，避免泄露模型响应正文。
        return Err(CompactError::Engine(
            "summary model returned an API error".to_owned(),
        ));
    }
    Ok(summary.to_owned())
}

/// 模型运行时摘要客户端：解析会话模型路由并发出一次纯文本请求。
struct RuntimeSummaryClient {
    run: PluginRunContext,
}

impl SummaryClient for RuntimeSummaryClient {
    fn summarize<'a>(
        &'a self,
        session_id: &'a core_contracts::SessionId,
        model: &'a ModelRef,
        system_prompt: &'a str,
        transcript: &'a str,
    ) -> BoxFuture<'a, Result<CompactSummary, CompactError>> {
        let run = self.run.clone();
        let session_id = session_id.clone();
        let model = model.clone();
        let system_prompt = system_prompt.to_owned();
        let transcript = transcript.to_owned();
        Box::pin(async move {
            let service = run.get::<LlmRuntimeService>().map_err(|error| {
                CompactError::Engine(format!("model runtime unavailable: {error:?}"))
            })?;
            let signal = CancellationToken::new();
            let mut context = call_context(&session_id);
            context.cancellation_token = signal.clone();
            let routes = core_runtime_services::llm::SessionModelRoutes::resolve(
                self.run.context(),
                &mut context,
            )
            .map_err(|error| CompactError::Engine(format!("model route unavailable: {error:?}")))?;
            let mut controls = CallControls::default();
            controls.max_output_tokens_override = Some(SUMMARY_MAX_OUTPUT_TOKENS as u32);
            let options = PrepareCallOptions {
                target: Some(model_target(&model)),
                controls: Some(controls),
            };
            let mut metadata = CallMetadata::default();
            metadata.query_source = Some("compact".to_owned());
            metadata.trace_id = Some(Uuid::new_v4().to_string());
            let prepare_signal = signal.clone();
            let system_chars = system_prompt.chars().count();
            let transcript_chars = transcript.chars().count();
            let call = AdapterCall {
                messages: vec![AdapterMessage {
                    role: Role::User,
                    content: MessageContent::Text(transcript),
                }],
                system: vec![SystemBlock {
                    text: system_prompt,
                    cache_control: None,
                }],
                tools: Vec::new(),
                metadata,
                purpose: CallPurpose::Compaction,
                budget: Some(CallBudget {
                    max_attempts: NonZeroU32::new(1).expect("one attempt is non-zero"),
                    deadline: Instant::now() + SUMMARY_MODEL_TIMEOUT,
                }),
                task_budget: None,
                signal,
            };
            service
                .call_async(|service, _| async move {
                    let api = service.bind(context, routes.as_ref()).map_err(|error| {
                        CompactError::Engine(format!("model call unavailable: {error:?}"))
                    })?;
                    let prepared = api
                        .prepare_call(Some(options), Some(prepare_signal))
                        .await
                        .map_err(|error| {
                            CompactError::Engine(format!("model call unavailable: {error:?}"))
                        })?;
                    // 摘要调用最长等待 SUMMARY_MODEL_TIMEOUT：开始、首块与终态各记一条，
                    // 只记长度与耗时，不记提示词、转录与回复正文。
                    let started = Instant::now();
                    let mut usage_output_tokens = 0_u64;
                    agent_telemetry::event!(
                        Info,
                        "compact_llm_model_call_started",
                        session_id = &session_id,
                    );
                    tracing::info!(
                        target: LOG_TARGET,
                        session_id = %session_id,
                        system_chars,
                        transcript_chars,
                        "compact_llm_model_call_started"
                    );
                    // 只在终态分块之前收到过其他分块时才有值：表示模型已经开始输出。
                    let mut first_chunk_ms: Option<u64> = None;
                    let mut chunks = prepared.stream(call);
                    while let Some(chunk) = chunks.next().await {
                        match chunk {
                            Chunk::Finish(Ok(reply)) => {
                                let output_tokens = if reply.usage.output_tokens > 0 {
                                    reply.usage.output_tokens
                                } else {
                                    usage_output_tokens
                                };
                                let mut text = String::new();
                                for block in reply.content {
                                    match block {
                                        ContentBlock::Text { text: chunk, .. } => {
                                            text.push_str(&chunk);
                                        }
                                        ContentBlock::ToolUse { name, .. } => {
                                            return Err(CompactError::Engine(format!(
                                                "summary model requested a tool instead of text: {name}"
                                            )));
                                        }
                                        _ => {}
                                    }
                                }
                                agent_telemetry::event!(
                                    Info,
                                    "compact_llm_model_call_finished",
                                    session_id = &session_id,
                                );
                                tracing::info!(
                                    target: LOG_TARGET,
                                    session_id = %session_id,
                                    elapsed_ms = elapsed_ms(started),
                                    first_chunk_ms,
                                    text_chars = text.chars().count(),
                                    output_tokens,
                                    "compact_llm_model_call_finished"
                                );
                                return Ok(CompactSummary { text, output_tokens });
                            }
                            Chunk::Finish(Err(failure)) => {
                                agent_telemetry::event!(
                                    Warn,
                                    "compact_llm_model_call_failed",
                                    session_id = &session_id,
                                );
                                tracing::warn!(
                                    target: LOG_TARGET,
                                    session_id = %session_id,
                                    elapsed_ms = elapsed_ms(started),
                                    first_chunk_ms,
                                    category = ?failure.category,
                                    "compact_llm_model_call_failed"
                                );
                                return Err(stream_failure(
                                    failure.category,
                                    first_chunk_ms.is_some(),
                                ));
                            }
                            Chunk::Usage(usage) => {
                                usage_output_tokens = usage.output_tokens;
                            }
                            _ => {
                                if first_chunk_ms.is_none() {
                                    first_chunk_ms = Some(elapsed_ms(started));
                                    agent_telemetry::event!(
                                        Debug,
                                        "compact_llm_model_first_chunk",
                                        session_id = &session_id,
                                    );
                                    tracing::debug!(
                                        target: LOG_TARGET,
                                        session_id = %session_id,
                                        elapsed_ms = first_chunk_ms,
                                        "compact_llm_model_first_chunk"
                                    );
                                }
                            }
                        }
                    }
                    Err(CompactError::Engine(
                        "summary model stream ended without a final reply".to_owned(),
                    ))
                })
                .await
                .map_err(|error| {
                    CompactError::Engine(format!("summary model call failed: {error}"))
                })?
        })
    }
}

/// 已经过的毫秒数；超出 `u64` 时饱和（`Duration::as_millis` 返回 `u128`）。
fn elapsed_ms(started: Instant) -> u64 {
    u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX)
}

/// 模型调用的上下文：以独立请求标识发起，带上会话和统一的调用截止时间。
fn call_context(session_id: &core_contracts::SessionId) -> CallContext {
    let request_id = Uuid::new_v4().to_string();
    let mut context = CallContext::new(
        RequestId::new(request_id.clone()),
        TraceId::new(request_id),
        Instant::now() + SUMMARY_MODEL_TIMEOUT,
        SubjectId::new("compact-llm"),
    );
    context.session_id = Some(session_id.clone());
    context
}

fn map_model_failure(category: ErrorCategory) -> CompactError {
    match category {
        // 契约没有独立的 prompt-too-long 类别：资源耗尽按 PTL 交给两阶段恢复。
        ErrorCategory::ResourceExhausted => CompactError::PromptTooLong,
        category => CompactError::Engine(format!("summary model call failed: {category:?}")),
    }
}

/// 摘要流以失败结束时映射为压缩错误；`response_started` 表示失败前已经收到过分块。
fn stream_failure(category: ErrorCategory, response_started: bool) -> CompactError {
    match (category, response_started) {
        // 提示词过长在模型开始回答前就会被拒绝；开始输出之后的资源耗尽是响应体超过
        // 模型传输层的字节上限被截断，裁剪提示词重发无济于事。
        (ErrorCategory::ResourceExhausted, true) => CompactError::Engine(
            "summary response exceeded the model transport byte limit".to_owned(),
        ),
        (category, _) => map_model_failure(category),
    }
}

/// 兼容 `provider/model` 形态：有 provider 前缀时限定路由，否则按模型 ID 在作用域内解析。
fn model_target(model: &ModelRef) -> ModelTargetOptions {
    ModelTargetOptions {
        route: model
            .provider_id
            .clone()
            .filter(|provider_id| !provider_id.is_empty()),
        model_id: Some(model.model_id.clone()),
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/codeagent/compact_llm/tests.rs"]
mod tests;
