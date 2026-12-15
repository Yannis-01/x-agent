//! compact-reactive：续推询问处理器、手动压缩接管处理器与响应式压缩过程事件的发布。
//!
//! 触发方只经 compact 的入口启动压缩：续推询问内先把工具结果落盘为预览，再调用
//! `request_compaction(trigger=Reactive)`，压缩范围只到当前轮以前，提交由压缩主流程完成；
//! 仅响应式模式下接管手动压缩时调用 `generate_summary`，提交同样由压缩主流程完成一次。
//! 本插件只维护每会话的失败序列状态与进行中标记。

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use agent_runtime_contracts::execution_and_scheduling::{Continuation, Phase, PhaseResult};
use agent_runtime_contracts::services::execution_and_scheduling::loop_events::LoopContinuationInput;
use agent_runtime_contracts::services::execution_and_scheduling::{
    LoopStage, LoopStageNotification,
};
use context_management_contracts::session::service::SessionService;
use context_management_contracts::session::{MessageId, MessageView};
use context_management_contracts::session_management::compact::compact::CompactManualRequestedArgs;
use context_management_contracts::session_management::compact::{
    CompactDirection, CompactError, CompactManualRequestedDecision, CompactRequest, CompactTrigger,
    CompactionCommitted, CompactionDelta, CompactionEndReason, CompactionEnded, CompactionFailure,
    CompactionResult, CompactionStarted,
};
use context_management_contracts::session_management::service::compact::{
    CompactService, CompactionDeltaEvent, CompactionEndedEvent, CompactionStartedEvent,
};
use cordis_plugin_sdk::{CallbackError, PluginRunContext};
use core_contracts::{
    CallContext, CancellationToken, ModelRef, RequestId, SessionId, SubjectId, TraceId,
};
use core_runtime_services::llm::SessionModelFallback;
use model_access_contracts::LlmRuntimeService;
use uuid::Uuid;

use super::config::reactive_only_mode;
use super::detect::is_context_limit_error;
use super::footprint::{self, Footprint, trim_budget};
use super::state::{ReactiveSessions, begin_step};
use crate::codeagent::compact::{CompactHookError, boundary_message, summary_message};
use crate::codeagent::context_persist::ContextPersist;
use crate::codeagent::event_envelope::envelope_for;

const LOG_TARGET: &str = "codeagent_compact_reactive";
/// 单次响应式压缩的截止时间，与自动压缩插件的取值一致。
const COMPACTION_DEADLINE: Duration = Duration::from_secs(10 * 60);
/// 续推回答里的来源标识。
const SOURCE: &str = "compact-reactive";
/// 续推成功后回答里的原因。
const RETRY_REASON: &str = "reactive_compact_retry";
/// 只靠工具结果落盘让会话变小时续推的原因。
const FALLBACK_REASON: &str = "reactive_compact_fallback";
/// 超限恢复时始终保留原文的最近工具结果组数，与压缩引擎的两阶段恢复一致。
const KEEP_RECENT_TOOL_RESULTS: usize = 2_usize;
/// 失败时结束事件里的错误码：错误正文不进事件与日志。
const FAILURE_CODE: &str = "compaction_failed";

/// 本轮解析到的模型与它声明的上下文窗口。
struct ResolvedModel {
    model: ModelRef,
    /// 模型声明的总上下文窗口；拿不到时为 `None`。
    context_window: Option<u32>,
}

/// 一次响应式压缩调用的结局：决定是否需要兜底裁剪与能否重试。
#[derive(Clone, Copy, PartialEq, Eq)]
enum CompactOutcome {
    /// 压缩已提交。
    Committed,
    /// 压缩失败（服务缺席、摘要失败等），改为继续落盘工具结果。
    Failed,
    /// 用户取消或宿主中止，不写会话、不重试。
    Aborted,
    /// 本失败序列内压缩已停滞，本次没有调用。
    Skipped,
}

/// 响应式压缩插件：持有每会话的失败序列状态与当前 Cordis 代次。
#[derive(Clone)]
pub struct CompactReactive {
    run: PluginRunContext,
    sessions: Arc<Mutex<ReactiveSessions>>,
    /// 工具结果落盘能力；媒体服务缺席时为 `None`，恢复只靠 LLM 压缩。
    persist: Option<ContextPersist>,
}

impl CompactReactive {
    /// 以当前 Cordis 代次的运行上下文构造插件。
    pub fn new(run: PluginRunContext, persist: Option<ContextPersist>) -> Self {
        Self {
            run,
            sessions: Arc::default(),
            persist,
        }
    }

    /// 续推询问处理器：错误原因为上下文超限时恢复会话，让本轮可以重试。
    ///
    /// 恢复不设次数上限，当前轮（最后一条用户消息及其后的全部消息）始终保留：
    ///
    /// 1. 先把当前轮以前的历史工具结果落盘为预览；
    /// 2. 再做 LLM 压缩，范围只到当前轮以前；提交后以压缩原因重试，提交后没有让会话
    ///    变小的压缩记为停滞；
    /// 3. 压缩失败或已停滞时继续把当前轮里较早的工具结果落盘（最近两组保留），有结果落盘
    ///    才以兜底原因重试。
    ///
    /// 工具结果都已落盘、压缩又无法提交时返回 `None`，运行按原错误结束。其他错误原因，以及
    /// 压缩被中止（用户取消或宿主 hook 拒绝）时原样返回下游决定。
    pub async fn on_loop_continuation(&self, input: LoopContinuationInput) -> Option<Continuation> {
        if !is_context_limit_error(input.error.as_ref()) {
            return None;
        }
        let run_id = input.run_id.to_string();
        let session_id = &input.session_id;
        let step = begin_step(&self.sessions, session_id, &run_id)?;
        let turn = self.current_turn(session_id).await;
        let before = self.footprint(session_id).await;
        let resolved = self.prepare(session_id).await;
        let budget = trim_budget(
            resolved
                .as_ref()
                .and_then(|resolved| resolved.context_window),
        );
        let history = self.offload(session_id, turn.as_ref(), budget).await;
        let outcome = match (&turn, &resolved, step.compaction_allowed()) {
            (Some(turn), Some(resolved), true) => self.compact(session_id, turn, resolved).await,
            _ => CompactOutcome::Skipped,
        };
        match outcome {
            CompactOutcome::Aborted => None,
            CompactOutcome::Committed => {
                if !self.shrank(session_id, before).await {
                    step.mark_compaction_stalled();
                }
                Some(retry(RETRY_REASON))
            }
            CompactOutcome::Failed | CompactOutcome::Skipped => {
                let offloaded = history + self.offload(session_id, None, budget).await;
                (offloaded > 0).then(|| retry(FALLBACK_REASON))
            }
        }
    }

    /// 手动压缩 hook 处理器：仅响应式模式下接管非定向的手动压缩。
    ///
    /// - 开关关闭、读不到会话消息或模型时返回 `Ok(Continue)`，由压缩主流程按默认路径处理。
    /// - 生成成功时返回接管结果；提交由压缩主流程完成，成功的 `delta` 与 `ended` 也由它在
    ///   提交成功之后发布。
    /// - 生成失败或中止时，先发布带错误的 `ended`，再以错误结束事件：主流程据此把这次手动
    ///   压缩直接以失败或中止结束，不回退到默认路径再压缩一次。
    pub async fn on_manual_requested(
        &self,
        args: &CompactManualRequestedArgs,
    ) -> Result<CompactManualRequestedDecision, CallbackError> {
        if !reactive_only_mode() {
            return Ok(CompactManualRequestedDecision::Continue);
        }
        let session_id = args.session_id.clone();
        // TODO(compact-reactive): 设计文档规定了提交票据（操作标识与目标修订号）随预备摘要
        // 租约传递、提交时核对修订号；但 `pre/compact` 的决策只能携带 `CompactionResult`，
        // 该类型没有提交票据字段，手动接管返回的也是同一类型，修订号带不到提交步骤。本次
        // 不核对修订号，接受「生成摘要与会话提交之间有新消息写入」的不一致窗口。待契约仓为
        // `CompactionResult` 或 `PreCompactDecision` 补充提交票据字段后，在此处读取并记录生成
        // 摘要时的会话修订号，由主流程在提交时核对，修订号不一致则以修订冲突失败。
        let Some(resolved) = self.prepare(&session_id).await else {
            return Ok(CompactManualRequestedDecision::Continue);
        };
        let operation_id = Uuid::new_v4().to_string();
        self.publish_started(&session_id, &operation_id);
        let summary = self
            .generate_summary(
                &session_id,
                &resolved.model,
                args.custom_instructions.clone(),
                operation_id.clone(),
            )
            .await;
        match summary {
            Ok(raw_summary) => Ok(CompactManualRequestedDecision::UseCompactionResult(
                Box::new(self.manual_result(operation_id, raw_summary)),
            )),
            Err(error) => {
                let aborted = matches!(error, CompactError::Aborted);
                self.publish_ended(
                    &session_id,
                    &operation_id,
                    if aborted {
                        CompactionEndReason::Aborted
                    } else {
                        CompactionEndReason::Auto
                    },
                    None,
                    (!aborted).then_some(FAILURE_CODE.to_owned()),
                );
                if !aborted {
                    // 日志只记错误码，不记错误正文。
                    tracing::warn!(
                        target: LOG_TARGET,
                        session_id = %session_id,
                        error_code = FAILURE_CODE,
                        "compact_reactive_manual_takeover_failed"
                    );
                }
                // TODO(compact-reactive): 契约的手动压缩决策没有「已接管但未成功」的取值，这里
                // 以瀑布事件的错误通道表达；契约补充失败取值后改为直接返回。
                Err(CallbackError::with_source(CompactHookError::new(error)))
            }
        }
    }

    /// `LoopStageEvent` 的观察入口：成功模型请求结束失败序列，运行结束删除会话状态。
    ///
    /// - 单轮 `Finalized` 不清除状态：失败后的重试开新轮时仍属同一失败序列；
    /// - `After(ModelRequest, Completed)` 表示这次请求确实装进了窗口，长运行继续跑下去后
    ///   再遇到新的超限时重新获得完整的恢复机会；
    /// - `LoopEnd` 删除整个状态，下一次运行重新开始。
    pub fn on_loop_stage(&self, payload: &LoopStageNotification) {
        match payload.stage {
            LoopStage::After {
                phase: Phase::ModelRequest,
                result: PhaseResult::Completed,
                ..
            } => {
                self.sessions().record_progress(&payload.session_id);
            }
            LoopStage::LoopEnd { .. } => {
                self.sessions().remove(&payload.session_id);
            }
            _ => {}
        }
    }

    /// `session.closed` 订阅处理器：删除该会话的防循环状态。
    pub fn on_session_closed(&self, session_id: &SessionId) {
        self.sessions().remove(session_id);
    }

    fn sessions(&self) -> std::sync::MutexGuard<'_, ReactiveSessions> {
        self.sessions
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// 执行一次响应式压缩并发布过程事件，返回提交、失败或中止的结局。
    ///
    /// 压缩范围从会话开头到 `turn` 这条用户消息之前：摘要只替换当前轮以前的内容，当前轮
    /// 里的用户输入、工具调用与结果全部保留。
    async fn compact(
        &self,
        session_id: &SessionId,
        turn: &MessageId,
        resolved: &ResolvedModel,
    ) -> CompactOutcome {
        let ResolvedModel { model, .. } = resolved;
        let compact = match self.run.get::<CompactService>() {
            Ok(compact) => compact,
            Err(error) => {
                tracing::warn!(
                    target: LOG_TARGET,
                    session_id = %session_id,
                    error = ?error,
                    "compact_reactive_compact_service_unavailable"
                );
                return CompactOutcome::Failed;
            }
        };
        let operation_id = Uuid::new_v4().to_string();
        self.publish_started(session_id, &operation_id);
        let request = CompactRequest {
            operation_id: operation_id.clone(),
            trigger: CompactTrigger::Reactive,
            custom_instructions: None,
            message_id: Some(turn.clone()),
            direction: Some(CompactDirection::UpTo),
            model: model.clone(),
            deadline: Instant::now() + COMPACTION_DEADLINE,
            // TODO(compact-reactive): 续推询问的入参不带本轮的取消令牌，这里使用新建的独立令牌。
            // 接入运行时的取消信号后改为随轮次中止。
            cancellation: CancellationToken::new(),
        };
        let outcome = compact
            .call_async(|service, _| async move {
                service.api.request_compaction(session_id, request).await
            })
            .await
            .unwrap_or_else(|error| {
                Err(CompactionFailure::Failed {
                    error: error.to_string(),
                    operation_id: operation_id.clone(),
                })
            });
        self.publish_outcome(session_id, &operation_id, &outcome);
        match outcome {
            Ok(_) => CompactOutcome::Committed,
            Err(CompactionFailure::Aborted { .. }) => CompactOutcome::Aborted,
            Err(_) => CompactOutcome::Failed,
        }
    }

    /// 把尚未落盘的工具结果落盘为会话媒体，消息里只留预览与路径；返回落盘的结果条数。
    ///
    /// `before` 限定只处理这条消息之前的结果（把当前轮排除在外），`None` 表示直到视图末尾；
    /// 最近的 [`KEEP_RECENT_TOOL_RESULTS`] 组工具结果始终保留原文。
    async fn offload(
        &self,
        session_id: &SessionId,
        before: Option<&MessageId>,
        budget: u64,
    ) -> usize {
        let Some(persist) = &self.persist else {
            return 0;
        };
        let count = persist
            .persist_for_recovery(session_id, before, KEEP_RECENT_TOOL_RESULTS, budget)
            .await;
        tracing::debug!(
            target: LOG_TARGET,
            session_id = %session_id,
            persisted = count,
            "compact_reactive_tool_results_persisted"
        );
        usize::try_from(count).unwrap_or(0)
    }

    /// 当前轮的起点（最后一条用户消息）的标识；读不到消息或没有用户消息时返回 `None`。
    async fn current_turn(&self, session_id: &SessionId) -> Option<MessageId> {
        footprint::current_turn(&self.view(session_id).await?.messages)
    }

    /// 读取会话消息视图；服务缺席或读取失败时返回 `None`。
    async fn view(&self, session_id: &SessionId) -> Option<MessageView> {
        let session = self.run.get::<SessionService>().ok()?;
        session
            .call(|service, _| service.api.get_session_messages(session_id, None))
            .ok()
            .and_then(Result::ok)
    }

    /// 会话当前的规模；读不到消息时返回 `None`。
    async fn footprint(&self, session_id: &SessionId) -> Option<Footprint> {
        Some(footprint::footprint(&self.view(session_id).await?.messages))
    }

    /// 压缩提交后会话是否确实变小；读不到消息时视为没有变小。
    async fn shrank(&self, session_id: &SessionId, before: Option<Footprint>) -> bool {
        let after = self.footprint(session_id).await;
        tracing::debug!(
            target: LOG_TARGET,
            session_id = %session_id,
            ?before,
            ?after,
            "compact_reactive_footprint"
        );
        match (before, after) {
            (Some(before), Some(after)) => after < before,
            _ => false,
        }
    }

    /// 读取会话消息并解析模型与上下文窗口：消息少于 2 条或任一步失败时不触发压缩。
    async fn prepare(&self, session_id: &SessionId) -> Option<ResolvedModel> {
        let session = self.run.get::<SessionService>().ok()?;
        let messages = session
            .call(|service, _| service.api.get_session_messages(session_id, None))
            .ok()?
            .ok()?;
        if messages.messages.len() < 2 {
            tracing::debug!(
                target: LOG_TARGET,
                session_id = %session_id,
                messages = messages.messages.len(),
                "compact_reactive_not_enough_messages"
            );
            return None;
        }
        self.query_resolved_model(session_id).await
    }

    /// 通过模型运行时的会话作用域解析本轮模型与它声明的上下文窗口；解析不到时返回 `None`。
    ///
    /// 窗口查询失败时退回只解析模型：这时拿不到窗口大小，裁剪预算只取下限。
    async fn query_resolved_model(&self, session_id: &SessionId) -> Option<ResolvedModel> {
        let service = self.run.get::<LlmRuntimeService>().ok()?;
        let context = model_call_context(session_id);
        service
            .call_async(|service, _| async move {
                let api = service.bind(context.clone(), None).ok()?;
                let window = SessionModelFallback::Initial
                    .scope(&context, api.model_context_window(None))
                    .await;
                match window {
                    Ok(window) => Some(ResolvedModel {
                        model: window.model,
                        context_window: Some(window.context_window),
                    }),
                    Err(_) => {
                        let prepared = SessionModelFallback::Initial
                            .scope(&context, api.prepare_call(None, None))
                            .await
                            .ok()?;
                        Some(ResolvedModel {
                            model: prepared.model_info.model.clone(),
                            context_window: None,
                        })
                    }
                }
            })
            .await
            .ok()
            .flatten()
    }

    /// 只生成摘要、不提交：供仅响应式模式接管手动压缩时使用。
    async fn generate_summary(
        &self,
        session_id: &SessionId,
        model: &ModelRef,
        custom_instructions: Option<String>,
        operation_id: String,
    ) -> Result<String, CompactError> {
        let compact = self.run.get::<CompactService>().map_err(|_| {
            tracing::warn!(
                target: LOG_TARGET,
                session_id = %session_id,
                "compact_reactive_compact_service_unavailable"
            );
            CompactError::Engine(FAILURE_CODE.to_owned())
        })?;
        let request = CompactRequest {
            operation_id,
            trigger: CompactTrigger::Reactive,
            custom_instructions,
            message_id: None,
            direction: None,
            model: model.clone(),
            deadline: Instant::now() + COMPACTION_DEADLINE,
            cancellation: CancellationToken::new(),
        };
        compact
            .call_async(|service, _| async move {
                service.api.generate_summary(session_id, request).await
            })
            .await
            .map_err(|_| CompactError::Engine(FAILURE_CODE.to_owned()))?
    }

    /// 被接管的手动压缩结果：边界与摘要消息以新生成的操作标识构造，提交由压缩主流程完成。
    fn manual_result(&self, operation_id: String, raw_summary: String) -> CompactionResult {
        CompactionResult {
            boundary_marker: boundary_message(&operation_id),
            summary_messages: vec![summary_message(&operation_id, &raw_summary)],
            attachments: Vec::new(),
            hook_results: Vec::new(),
            messages_to_keep: None,
            pre_compact_token_count: 0,
            post_compact_token_count: 0,
            true_post_compact_token_count: 0,
            trigger: CompactTrigger::Manual,
            messages_summarized: 0,
            direction: None,
            raw_summary,
        }
    }

    fn publish_outcome(
        &self,
        session_id: &SessionId,
        operation_id: &str,
        outcome: &Result<CompactionCommitted, CompactionFailure>,
    ) {
        match outcome {
            Ok(committed) => {
                self.publish_ended(
                    session_id,
                    operation_id,
                    CompactionEndReason::Auto,
                    Some(committed.summary_text.clone()),
                    None,
                );
            }
            Err(CompactionFailure::Aborted { .. }) => {
                self.publish_ended(
                    session_id,
                    operation_id,
                    CompactionEndReason::Aborted,
                    None,
                    None,
                );
            }
            Err(CompactionFailure::Failed { .. }) => {
                tracing::warn!(
                    target: LOG_TARGET,
                    session_id = %session_id,
                    operation_id,
                    error_code = FAILURE_CODE,
                    "compact_reactive_compaction_failed"
                );
                self.publish_ended(
                    session_id,
                    operation_id,
                    CompactionEndReason::Auto,
                    None,
                    Some(FAILURE_CODE.to_owned()),
                );
            }
        }
    }

    fn publish_started(&self, session_id: &SessionId, operation_id: &str) {
        if let Err(error) = self
            .run
            .context()
            .emit::<CompactionStartedEvent>(envelope_for::<CompactionStartedEvent, _>(
                session_id,
                CompactionStarted {
                    operation_id: operation_id.to_owned(),
                    trigger: CompactTrigger::Reactive,
                },
            ))
        {
            tracing::warn!(
                target: LOG_TARGET,
                session_id = %session_id,
                operation_id,
                error = ?error,
                "compact_reactive_started_publish_failed"
            );
        }
    }

    /// 发布摘要增量：成功时把整段摘要作为一条 delta 发送。
    fn publish_delta(&self, session_id: &SessionId, operation_id: &str, text: &str) {
        if let Err(publish) = self
            .run
            .context()
            .emit::<CompactionDeltaEvent>(envelope_for::<CompactionDeltaEvent, _>(
                session_id,
                CompactionDelta {
                    operation_id: operation_id.to_owned(),
                    text: text.to_owned(),
                },
            ))
        {
            tracing::warn!(
                target: LOG_TARGET,
                session_id = %session_id,
                operation_id,
                error = ?publish,
                "compact_reactive_delta_publish_failed"
            );
        }
    }

    /// 发布结束事件；成功时先发布一条全文摘要增量。
    ///
    /// 摘要不做真实流式增量：提交完成后把整段摘要作为一条 delta，与 ended 一起发送。
    fn publish_ended(
        &self,
        session_id: &SessionId,
        operation_id: &str,
        reason: CompactionEndReason,
        summary_text: Option<String>,
        error: Option<String>,
    ) {
        if let Some(text) = &summary_text {
            self.publish_delta(session_id, operation_id, text);
        }
        if let Err(publish) = self
            .run
            .context()
            .emit::<CompactionEndedEvent>(envelope_for::<CompactionEndedEvent, _>(
                session_id,
                CompactionEnded {
                    operation_id: operation_id.to_owned(),
                    message_id: None,
                    reason,
                    trigger: CompactTrigger::Reactive,
                    recent: None,
                    error,
                    pre_tokens: None,
                    post_tokens: None,
                    summary_text,
                },
            ))
        {
            tracing::warn!(
                target: LOG_TARGET,
                session_id = %session_id,
                operation_id,
                error = ?publish,
                "compact_reactive_ended_publish_failed"
            );
        }
    }
}

/// 两个插件的业务调用上下文：主体为插件名，超时 5 秒。
fn model_call_context(session_id: &SessionId) -> CallContext {
    let request_id = Uuid::new_v4().to_string();
    let mut context = CallContext::new(
        RequestId::new(request_id.clone()),
        TraceId::new(request_id),
        Instant::now() + Duration::from_secs(5),
        SubjectId::new("compact-reactive"),
    );
    context.session_id = Some(session_id.clone());
    context
}

/// 安排一次重试：继续本轮，来源为响应式压缩，原因说明是压缩提交还是工具结果落盘。
fn retry(reason: &str) -> Continuation {
    Continuation {
        is_continue: true,
        source: SOURCE.to_owned(),
        reason: reason.to_owned(),
        input: None,
    }
}
