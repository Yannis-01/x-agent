//! compact-reactive：续推询问处理器、手动压缩接管处理器与响应式压缩过程事件的发布。
//!
//! 续推询问内的恢复固定为「裁剪一段工具结果，再调用 `request_compaction(trigger=Reactive)`
//! 压缩最后一轮之前的内容」，压缩没有让会话变小就再裁一段、再压缩，最多三次；仍不行时
//! 把最后一轮也纳入压缩。提交由压缩主流程完成。仅响应式模式下接管手动压缩时调用
//! `generate_summary`，提交同样由压缩主流程完成一次。本插件只维护每会话的超限次数与
//! 进行中标记。

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use agent_runtime_contracts::execution_and_scheduling::{Continuation, Phase, PhaseResult};
use agent_runtime_contracts::services::execution_and_scheduling::loop_events::LoopContinuationInput;
use agent_runtime_contracts::services::execution_and_scheduling::{
    LoopStage, LoopStageNotification,
};
use context_management_contracts::session::service::SessionService;
use context_management_contracts::session::{MessageExt, MessageId, MessageView};
use context_management_contracts::session_management::compact::compact::CompactManualRequestedArgs;
use context_management_contracts::session_management::compact::{
    CompactDirection, CompactError, CompactManualRequestedDecision, CompactRequest,
    CompactResultOrigin, CompactSummary, CompactTrigger, CompactionCommitted, CompactionDelta,
    CompactionEndReason, CompactionEnded, CompactionFailure, CompactionResult, CompactionStarted,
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
use super::trim::{TrimReport, apply_trim, select_trim};
use crate::codeagent::compact::{boundary_message, compact_error_kind, summary_message};
use crate::codeagent::event_envelope::public_envelope_for;

pub(super) const LOG_TARGET: &str = "codeagent_compact_reactive";
/// 单次响应式压缩的截止时间，与自动压缩插件的取值一致。
const COMPACTION_DEADLINE: Duration = Duration::from_secs(10 * 60);
/// 续推回答里的来源标识。
const SOURCE: &str = "compact-reactive";
/// 续推成功后回答里的原因。
const RETRY_REASON: &str = "reactive_compact_retry";
/// 每次超限最多裁剪的次数：每次裁剪一段后都重新压缩，哪一次压缩成功就结束。
const MAX_TRIM_STEPS: usize = 3_usize;
/// 超限恢复时始终保留原文的最近工具结果组数，与压缩引擎的两阶段恢复一致。
const KEEP_RECENT_TOOL_RESULTS: usize = 2_usize;
/// 失败时结束事件里的错误码：错误正文不进事件与日志。
const FAILURE_CODE: &str = "compaction_failed";
/// 中止时决策里的错误码：与 `CompactError::Aborted` 对应。
const ABORTED_CODE: &str = "aborted";

/// 接管失败的决策错误码：中止为 `aborted`，其余为失败码。
fn takeover_error_code(aborted: bool) -> &'static str {
    if aborted { ABORTED_CODE } else { FAILURE_CODE }
}
/// 没有可压缩的消息。
const NOT_ENOUGH_MESSAGES: &str = "not_enough_messages";
/// 压缩或模型服务不可用。
const SERVICE_UNAVAILABLE: &str = "service_unavailable";

/// 最后一轮的定位结果。
#[derive(Clone, Default)]
struct LocatedRound {
    /// 最后一轮第一条消息的标识。
    start: Option<MessageId>,
    /// 会话的消息数。
    messages: usize,
    /// 最后一轮里的消息数。
    count: Option<usize>,
}

/// 本轮解析到的模型与它声明的上下文窗口。
struct ResolvedModel {
    model: ModelRef,
    /// 模型声明的总上下文窗口；拿不到时为 `None`。
    context_window: Option<u32>,
}

/// 一次压缩调用的结局：决定能否重试，还是要再裁一段、或把最后一轮也纳入压缩。
#[derive(Clone, PartialEq, Eq)]
enum CompactOutcome {
    /// 压缩已提交，会话确实变小。
    Shrunk,
    /// 压缩已提交，但会话没有变小。
    Unchanged,
    /// 压缩没有提交；`kind` 是日志里的错误种类，不含错误正文。
    Failed { kind: &'static str },
    /// 用户取消或宿主中止，不写会话、不重试。
    Aborted,
}

/// 压缩范围。
#[derive(Clone, Copy)]
enum CompactScope<'a> {
    /// 会话开头到最后一轮第一条消息之前；没有最后一轮时无从压缩。
    BeforeRound(Option<&'a MessageId>),
    /// 整个会话，最后一轮也纳入。
    WholeSession,
}

impl CompactScope<'_> {
    /// 压缩请求里的定向：范围里没有消息可压缩时返回 `None`。
    fn request(&self) -> Option<(Option<MessageId>, Option<CompactDirection>)> {
        match self {
            Self::BeforeRound(Some(round)) => {
                Some((Some((*round).clone()), Some(CompactDirection::UpTo)))
            }
            Self::BeforeRound(None) => None,
            Self::WholeSession => Some((None, None)),
        }
    }

    /// 日志里的范围名称。
    fn name(&self) -> &'static str {
        match self {
            Self::BeforeRound(_) => "before_last_round",
            Self::WholeSession => "whole_session",
        }
    }
}

/// 分段恢复结束后下一步该做什么。
#[derive(Clone, Copy, PartialEq, Eq)]
enum Next {
    /// 某次压缩让会话变小，以它重试。
    Retry,
    /// 用户取消或宿主中止，恢复到此为止。
    Aborted,
    /// 仍压缩不了，把最后一轮也纳入压缩。
    WholeSession,
}

/// 响应式压缩插件：持有每会话的失败序列状态与当前 Cordis 代次。
#[derive(Clone)]
pub struct CompactReactive {
    run: PluginRunContext,
    sessions: Arc<Mutex<ReactiveSessions>>,
}

impl CompactReactive {
    /// 以当前 Cordis 代次的运行上下文构造插件。
    pub fn new(run: PluginRunContext) -> Self {
        Self {
            run,
            sessions: Arc::default(),
        }
    }

    /// 续推询问处理器：错误原因为上下文超限时恢复会话，让本轮可以重试。
    ///
    /// 每次超限都走同一套流程，压缩是必要步骤，不存在只裁剪不压缩的重试：
    ///
    /// 1. 裁剪一段最后一轮以前的工具结果，然后压缩最后一轮（最后一次模型交互产生的
    ///    消息）之前的内容；压缩让会话变小就以它重试；
    /// 2. 压缩没有让会话变小时回到第 1 步再裁一段、再压缩，最多裁
    ///    `MAX_TRIM_STEPS` 次；某一步没有可裁的结果时直接进入第 3 步；
    /// 3. 把最后一轮也纳入压缩（压缩整个会话），压缩让会话变小才重试。
    ///
    /// 第 3 步仍没有让会话变小、解析不到模型、没有可压缩的消息，或压缩被中止（用户
    /// 取消或宿主 hook 拒绝）时返回 `None`，运行按原错误结束。
    pub async fn on_loop_continuation(&self, input: LoopContinuationInput) -> Option<Continuation> {
        if !is_context_limit_error(input.error.as_ref()) {
            return None;
        }
        let run_id = input.run_id.to_string();
        let session_id = &input.session_id;
        let step = begin_step(&self.sessions, session_id, &run_id)?;
        let attempt = step.attempt();
        let resolved = match self.prepare(session_id).await {
            Ok((resolved, _anchor)) => resolved,
            Err(reason) => return self.stopped(session_id, attempt, reason),
        };
        let round = self.locate_round(session_id).await;
        agent_telemetry::event!(Info, "compact_reactive_triggered", session_id = &session_id);
        tracing::info!(
            target: LOG_TARGET,
            session_id = %session_id,
            attempt,
            messages = round.messages,
            round_messages = round.count,
            "compact_reactive_triggered"
        );
        let budget = trim_budget(resolved.context_window);
        let next = self
            .trim_then_compact(session_id, round.start.as_ref(), &resolved, budget)
            .await;
        let outcome = match next {
            Next::Retry => CompactOutcome::Shrunk,
            Next::Aborted => CompactOutcome::Aborted,
            Next::WholeSession => {
                self.compact(session_id, CompactScope::WholeSession, &resolved)
                    .await
            }
        };
        self.settle(session_id, attempt, outcome)
    }

    /// 分段恢复：最多 `MAX_TRIM_STEPS` 次「裁剪一段，再压缩最后一轮之前的内容」。
    async fn trim_then_compact(
        &self,
        session_id: &SessionId,
        round: Option<&MessageId>,
        resolved: &ResolvedModel,
        budget: u64,
    ) -> Next {
        for trim_step in 1..=MAX_TRIM_STEPS {
            let report = self.trim(session_id, round, budget, trim_step).await;
            let scope = CompactScope::BeforeRound(round);
            match self.compact(session_id, scope, resolved).await {
                CompactOutcome::Shrunk => return Next::Retry,
                CompactOutcome::Aborted => return Next::Aborted,
                CompactOutcome::Unchanged | CompactOutcome::Failed { .. } => {}
            }
            // 这一步没有可裁的结果：再裁也没有，直接把最后一轮纳入压缩。
            if report.results == 0_u32 {
                break;
            }
        }
        Next::WholeSession
    }

    /// 恢复的收尾：压缩让会话变小才重试，否则记下原因并交回下游决定。
    fn settle(
        &self,
        session_id: &SessionId,
        attempt: u32,
        outcome: CompactOutcome,
    ) -> Option<Continuation> {
        match outcome {
            CompactOutcome::Shrunk => {
                agent_telemetry::event!(Info, "compact_reactive_retry", session_id = &session_id);
                tracing::info!(
                    target: LOG_TARGET,
                    session_id = %session_id,
                    attempt,
                    "compact_reactive_retry"
                );
                Some(retry())
            }
            CompactOutcome::Aborted => self.stopped(session_id, attempt, "aborted"),
            CompactOutcome::Unchanged => self.stopped(session_id, attempt, "unchanged"),
            CompactOutcome::Failed { kind } => self.stopped(session_id, attempt, kind),
        }
    }

    /// 记录恢复到此为止的原因；这是唯一把超限错误交回运行的地方。
    fn stopped(&self, session_id: &SessionId, attempt: u32, reason: &str) -> Option<Continuation> {
        agent_telemetry::event!(Warn, "compact_reactive_stopped", session_id = &session_id);
        tracing::warn!(
            target: LOG_TARGET,
            session_id = %session_id,
            attempt,
            reason,
            "compact_reactive_stopped"
        );
        None
    }

    /// 裁剪一段最后一轮以前的工具结果：内容换成占位文本，不落盘。每次最多释放 `budget`
    /// 个预估 token；最近 `KEEP_RECENT_TOOL_RESULTS` 组结果与最后一轮保持原文。
    async fn trim(
        &self,
        session_id: &SessionId,
        before: Option<&MessageId>,
        budget: u64,
        trim_step: usize,
    ) -> TrimReport {
        let report = self.trim_session(session_id, before, budget).await;
        agent_telemetry::event!(
            Info,
            "compact_reactive_trim_finished",
            session_id = &session_id
        );
        tracing::info!(
            target: LOG_TARGET,
            session_id = %session_id,
            trim_step,
            trimmed_results = report.results,
            trimmed_images = report.images,
            freed_tokens = report.freed_tokens,
            budget_tokens = budget,
            "compact_reactive_trim_finished"
        );
        report
    }

    /// 选出并写回本次要裁的结果；读不到会话或没有可裁的结果时返回空统计。
    async fn trim_session(
        &self,
        session_id: &SessionId,
        before: Option<&MessageId>,
        budget: u64,
    ) -> TrimReport {
        let (Ok(session), Some(view)) = (
            self.run.get::<SessionService>(),
            self.view(session_id).await,
        ) else {
            return TrimReport::default();
        };
        let Some(trimmed) = select_trim(&view.messages, before, KEEP_RECENT_TOOL_RESULTS, budget)
        else {
            return TrimReport::default();
        };
        session
            .call_async(
                |service, _| async move { apply_trim(&service, session_id, &trimmed).await },
            )
            .await
            .unwrap_or_default()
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
        // 生成摘要时的最后一条消息随结果交给主流程：提交只替换到这条消息，之后追加的保留。
        let Ok((resolved, anchor)) = self.prepare(&session_id).await else {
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
            Ok(summary) => Ok(CompactManualRequestedDecision::UseCompactionResult(
                Box::new(self.manual_result(operation_id, summary, anchor)),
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
                    agent_telemetry::event!(
                        Warn,
                        "compact_reactive_manual_takeover_failed",
                        session_id = &session_id,
                    );
                    tracing::warn!(
                        target: LOG_TARGET,
                        session_id = %session_id,
                        error_code = FAILURE_CODE,
                        "compact_reactive_manual_takeover_failed"
                    );
                }
                // 已接管但未成功是手动压缩的正常终态之一：作为决策返回，主流程据此直接结束这次
                // 手动压缩，不回退默认路径。错误码进日志与 `ended`，原因只用于还原压缩错误。
                Ok(CompactManualRequestedDecision::TakeoverFailed {
                    error_code: takeover_error_code(aborted).to_owned(),
                    reason: compact_error_kind(&error).to_owned(),
                })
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

    /// 按范围执行一次压缩并发布过程事件，返回它是否让会话变小。
    async fn compact(
        &self,
        session_id: &SessionId,
        scope: CompactScope<'_>,
        resolved: &ResolvedModel,
    ) -> CompactOutcome {
        let Some((message_id, direction)) = scope.request() else {
            return CompactOutcome::Failed {
                kind: NOT_ENOUGH_MESSAGES,
            };
        };
        let before = self.footprint(session_id).await;
        let started = Instant::now();
        let outcome = self
            .request_compaction(session_id, resolved, message_id, direction)
            .await;
        let after = self.footprint(session_id).await;
        let outcome = match &outcome {
            Ok(_) if matches!((before, after), (Some(before), Some(after)) if after < before) => {
                CompactOutcome::Shrunk
            }
            Ok(_) => CompactOutcome::Unchanged,
            Err(CompactionFailure::Aborted { .. }) => CompactOutcome::Aborted,
            Err(CompactionFailure::Failed { error, .. }) => CompactOutcome::Failed {
                kind: failure_kind(error),
            },
        };
        self.log_compaction(
            session_id,
            scope,
            &outcome,
            before,
            after,
            started.elapsed(),
        );
        outcome
    }

    /// 记录一次压缩的范围、结果与会话消息数（含压缩产物）的变化；失败与中止用警告级别。
    fn log_compaction(
        &self,
        session_id: &SessionId,
        scope: CompactScope<'_>,
        outcome: &CompactOutcome,
        before: Option<Footprint>,
        after: Option<Footprint>,
        elapsed: Duration,
    ) {
        let (result, kind) = match outcome {
            CompactOutcome::Shrunk => ("shrunk", ""),
            CompactOutcome::Unchanged => ("unchanged", ""),
            CompactOutcome::Aborted => ("aborted", ""),
            CompactOutcome::Failed { kind } => ("failed", *kind),
        };
        macro_rules! finished {
            ($log:ident) => {
                tracing::$log!(
                    target: LOG_TARGET,
                    session_id = %session_id,
                    scope = scope.name(),
                    outcome = result,
                    error_kind = kind,
                    messages_before = before.map(|footprint| footprint.total()),
                    messages_after = after.map(|footprint| footprint.total()),
                    elapsed_ms = u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX),
                    "compact_reactive_compaction_finished"
                );
            };
        }
        if matches!(
            outcome,
            CompactOutcome::Failed { .. } | CompactOutcome::Aborted
        ) {
            finished!(warn);
        } else {
            finished!(info);
        }
    }

    /// 调用压缩主流程：范围由 `message_id` 与 `direction` 给出，不带范围时压缩整个会话。
    async fn request_compaction(
        &self,
        session_id: &SessionId,
        resolved: &ResolvedModel,
        message_id: Option<MessageId>,
        direction: Option<CompactDirection>,
    ) -> Result<CompactionCommitted, CompactionFailure> {
        let operation_id = Uuid::new_v4().to_string();
        let request = CompactRequest {
            operation_id: operation_id.clone(),
            trigger: CompactTrigger::Reactive,
            custom_instructions: None,
            message_id,
            direction,
            model: resolved.model.clone(),
            deadline: Instant::now() + COMPACTION_DEADLINE,
            // TODO(compact-reactive): 续推询问的入参不带本轮的取消令牌，这里使用新建的独立令牌。
            // 接入运行时的取消信号后改为随轮次中止。
            cancellation: CancellationToken::new(),
        };
        self.publish_started(session_id, &operation_id);
        let outcome = match self.run.get::<CompactService>() {
            Ok(compact) => compact
                .call_async(|service, _| async move {
                    service.api.request_compaction(session_id, request).await
                })
                .await
                .unwrap_or_else(|_| {
                    Err(CompactionFailure::Failed {
                        kind: "engine",
                        error: SERVICE_UNAVAILABLE.to_owned(),
                        operation_id: operation_id.clone(),
                    })
                }),
            Err(_) => Err(CompactionFailure::Failed {
                kind: "engine",
                error: SERVICE_UNAVAILABLE.to_owned(),
                operation_id: operation_id.clone(),
            }),
        };
        self.publish_outcome(session_id, &operation_id, &outcome);
        outcome
    }

    /// 最后一轮的定位：起点消息、会话消息数与最后一轮的消息数。
    async fn locate_round(&self, session_id: &SessionId) -> LocatedRound {
        let Some(view) = self.view(session_id).await else {
            return LocatedRound::default();
        };
        let start = footprint::current_round(&view.messages);
        let count = start
            .as_ref()
            .and_then(|id| {
                view.messages
                    .iter()
                    .position(|message| &message.head().id == id)
            })
            .map(|index| view.messages.len() - index);
        LocatedRound {
            start,
            messages: view.messages.len(),
            count,
        }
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

    /// 读取会话消息并解析模型：消息少于 2 条或解析不到模型时不压缩。
    ///
    /// 同时返回生成快照的最后一条消息：接管手动压缩时它成为提交区间的替换终点，主流程据此
    /// 只替换摘要覆盖到的范围，生成期间追加的消息原样保留。
    async fn prepare(
        &self,
        session_id: &SessionId,
    ) -> Result<(ResolvedModel, MessageId), &'static str> {
        let view = self.view(session_id).await.ok_or(SERVICE_UNAVAILABLE)?;
        let Some(anchor) = view.messages.last() else {
            return Err(NOT_ENOUGH_MESSAGES);
        };
        if view.messages.len() < 2_usize {
            return Err(NOT_ENOUGH_MESSAGES);
        }
        let resolved = self
            .query_resolved_model(session_id)
            .await
            .ok_or(SERVICE_UNAVAILABLE)?;
        Ok((resolved, anchor.head().id.clone()))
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
    ) -> Result<CompactSummary, CompactError> {
        let compact = self.run.get::<CompactService>().map_err(|_| {
            agent_telemetry::event!(
                Warn,
                "compact_reactive_compact_service_unavailable",
                session_id = &session_id,
            );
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
    ///
    /// `replace_until` 钉住生成摘要时的最后一条消息：提交只替换到它为止，摘要生成期间追加的
    /// 消息落在区间外、原样保留。契约里的 `commit_ticket` 字段本路径不再填写。
    fn manual_result(
        &self,
        operation_id: String,
        summary: CompactSummary,
        anchor: MessageId,
    ) -> CompactionResult {
        let raw_summary = summary.text;
        CompactionResult {
            boundary_marker: boundary_message(&operation_id),
            summary_messages: vec![summary_message(&operation_id, &raw_summary)],
            attachments: Vec::new(),
            hook_results: Vec::new(),
            replace_until: Some(anchor),
            pre_compact_token_count: 0,
            post_compact_token_count: 0,
            true_post_compact_token_count: 0,
            summary_output_tokens: summary.output_tokens,
            trigger: CompactTrigger::Manual,
            messages_summarized: 0,
            direction: None,
            raw_summary,
            commit_ticket: None,
            origin: CompactResultOrigin::Engine,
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
        if let Err(_publish) =
            self.run
                .context()
                .emit::<CompactionStartedEvent>(public_envelope_for::<CompactionStartedEvent, _>(
                    session_id,
                    CompactionStarted {
                        operation_id: operation_id.to_owned(),
                        trigger: CompactTrigger::Reactive,
                    },
                ))
        {
            agent_telemetry::event!(
                Warn,
                "compact_reactive_started_publish_failed",
                session_id = &session_id,
            );
            tracing::warn!(
                target: LOG_TARGET,
                session_id = %session_id,
                operation_id,
                "error.type" = "publish",
                "compact_reactive_started_publish_failed"
            );
        }
    }

    /// 发布摘要增量：成功时把整段摘要作为一条 delta 发送。
    fn publish_delta(&self, session_id: &SessionId, operation_id: &str, text: &str) {
        if let Err(_publish) =
            self.run
                .context()
                .emit::<CompactionDeltaEvent>(public_envelope_for::<CompactionDeltaEvent, _>(
                    session_id,
                    CompactionDelta {
                        operation_id: operation_id.to_owned(),
                        text: text.to_owned(),
                    },
                ))
        {
            agent_telemetry::event!(
                Warn,
                "compact_reactive_delta_publish_failed",
                session_id = &session_id,
            );
            tracing::warn!(
                target: LOG_TARGET,
                session_id = %session_id,
                operation_id,
                "error.type" = "publish",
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
        if let Err(_publish) =
            self.run
                .context()
                .emit::<CompactionEndedEvent>(public_envelope_for::<CompactionEndedEvent, _>(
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
            agent_telemetry::event!(
                Warn,
                "compact_reactive_ended_publish_failed",
                session_id = &session_id,
            );
            tracing::warn!(
                target: LOG_TARGET,
                session_id = %session_id,
                operation_id,
                "error.type" = "publish",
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

/// 压缩失败在日志里的种类：只认 `CompactError` 的变体名，其余一律记为引擎错误；错误正文
/// 不进日志。
fn failure_kind(error: &str) -> &'static str {
    const KINDS: [&str; 7] = [
        "Aborted",
        "DeadlineExceeded",
        "NotEnoughMessages",
        "PromptTooLong",
        "Engine",
        "RevisionConflict",
        "ValidationFailed",
    ];
    KINDS
        .iter()
        .copied()
        .find(|kind| error.starts_with(kind))
        .unwrap_or("engine")
}

/// 安排一次重试：继续本轮，来源为响应式压缩，原因是压缩让会话变小了。
fn retry() -> Continuation {
    Continuation {
        is_continue: true,
        source: SOURCE.to_owned(),
        reason: RETRY_REASON.to_owned(),
        input: None,
    }
}
