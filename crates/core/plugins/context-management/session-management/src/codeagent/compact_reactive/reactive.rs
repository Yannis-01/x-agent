//! compact-reactive：续推询问处理器、手动压缩接管处理器与响应式压缩过程事件的发布。
//!
//! 触发方只经 compact 的入口启动压缩：续推询问内调用 `request_compaction(trigger=Reactive)`
//! 并由压缩主流程提交；仅响应式模式下接管手动压缩时调用 `generate_summary`，提交仍由
//! 压缩主流程完成一次。本插件只维护每会话的防循环状态与进行中标记。

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use agent_runtime_contracts::execution_and_scheduling::Continuation;
use agent_runtime_contracts::services::execution_and_scheduling::loop_events::LoopContinuationInput;
use agent_runtime_contracts::services::execution_and_scheduling::{
    LoopStage, LoopStageNotification,
};
use context_management_contracts::session::service::SessionService;
use context_management_contracts::session_management::compact::compact::CompactManualRequestedArgs;
use context_management_contracts::session_management::compact::{
    CompactError, CompactManualRequestedDecision, CompactRequest, CompactTrigger,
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
use super::state::ReactiveSessions;
use crate::codeagent::compact::{CompactHookError, boundary_message, summary_message};

const LOG_TARGET: &str = "codeagent_compact_reactive";
/// 单次响应式压缩的截止时间，与自动压缩插件的取值一致。
const COMPACTION_DEADLINE: Duration = Duration::from_secs(10 * 60);
/// 续推成功后回答里的来源标识。
const RETRY_SOURCE: &str = "compact-reactive";
/// 续推成功后回答里的原因。
const RETRY_REASON: &str = "reactive_compact_retry";
/// 失败时结束事件里的错误码：错误正文不进事件与日志。
const FAILURE_CODE: &str = "compaction_failed";

/// 响应式压缩插件：持有每会话的防循环状态与当前 Cordis 代次。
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

    /// 续推询问处理器：错误原因为上下文超限时触发一次响应式压缩。
    ///
    /// 先把下游决定作为默认回答；只有压缩成功提交才改答「继续本轮」。其他错误原因、消息
    /// 不足、解析不到模型、本轮已压缩过、失败与中止都原样返回下游决定。
    // TODO(compact-reactive): 响应式压缩在真实路径上多数不会触发。agent-runtime 只在模型请求
    // 失败且失败里带有已知用量时才发布续推询问；本地窗口校验拒绝与上游返回 413 都不带用量，
    // 这两类超限不会到达本处理器。依赖 agent-runtime 在不带用量的超限失败上也发布续推询问后
    // 本路径才能覆盖它们。
    pub async fn on_loop_continuation(&self, input: LoopContinuationInput) -> Option<Continuation> {
        if !is_context_limit_error(input.error.as_ref()) {
            return None;
        }
        let turn_id = input.turn.turn_id.clone();
        if !self.begin(&input.session_id, turn_id.as_str()) {
            tracing::debug!(
                target: LOG_TARGET,
                session_id = %input.session_id,
                "compact_reactive_already_attempted"
            );
            return None;
        }
        let outcome = self.compact(&input.session_id).await;
        self.finish(&input.session_id, turn_id.as_str(), outcome.is_ok());
        match outcome {
            Ok(_) => Some(Continuation {
                is_continue: true,
                source: RETRY_SOURCE.to_owned(),
                reason: RETRY_REASON.to_owned(),
                input: None,
            }),
            Err(()) => None,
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
        let Some(model) = self.prepare(&session_id).await else {
            return Ok(CompactManualRequestedDecision::Continue);
        };
        let operation_id = Uuid::new_v4().to_string();
        self.publish_started(&session_id, &operation_id);
        let summary = self
            .generate_summary(
                &session_id,
                &model,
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

    /// `LoopStageEvent` 的轮次结束入口：阶段为 `Finalized` 或 `LoopEnd` 时删除该会话的状态。
    pub fn on_loop_stage(&self, payload: &LoopStageNotification) {
        if matches!(
            payload.stage,
            LoopStage::Finalized { .. } | LoopStage::LoopEnd { .. }
        ) {
            self.sessions().remove(&payload.session_id);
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

    /// 触发前的会话级判定：本轮已成功压缩过或已有压缩在进行中时返回 `false`。
    fn begin(&self, session_id: &SessionId, turn_id: &str) -> bool {
        self.sessions().begin(session_id, turn_id)
    }

    /// 压缩返回后更新状态：成功记录轮次，失败与中止只清除进行中标记。
    fn finish(&self, session_id: &SessionId, turn_id: &str, succeeded: bool) {
        self.sessions().finish(session_id, turn_id, succeeded);
    }

    /// 执行一次响应式压缩并发布过程事件；成功时返回 `Ok`。
    async fn compact(&self, session_id: &SessionId) -> Result<(), ()> {
        let Some(model) = self.prepare(session_id).await else {
            self.finish_early(session_id);
            return Err(());
        };
        let compact = match self.run.get::<CompactService>() {
            Ok(compact) => compact,
            Err(error) => {
                tracing::warn!(
                    target: LOG_TARGET,
                    session_id = %session_id,
                    error = ?error,
                    "compact_reactive_compact_service_unavailable"
                );
                self.finish_early(session_id);
                return Err(());
            }
        };
        let operation_id = Uuid::new_v4().to_string();
        self.publish_started(session_id, &operation_id);
        let request = CompactRequest {
            operation_id: operation_id.clone(),
            trigger: CompactTrigger::Reactive,
            custom_instructions: None,
            message_id: None,
            direction: None,
            model,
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
        outcome.map(|_| ()).map_err(|_| ())
    }

    /// 读取会话消息并解析模型：消息少于 2 条或任一步失败时不触发压缩。
    async fn prepare(&self, session_id: &SessionId) -> Option<ModelRef> {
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

    /// 通过模型运行时的会话作用域解析本轮模型；解析不到时返回 `None`。
    async fn query_resolved_model(&self, session_id: &SessionId) -> Option<ModelRef> {
        let service = self.run.get::<LlmRuntimeService>().ok()?;
        let context = model_call_context(session_id);
        service
            .call_async(|service, _| async move {
                let api = service.bind(context.clone(), None).ok()?;
                let window = SessionModelFallback::Initial
                    .scope(&context, api.model_context_window(None))
                    .await;
                match window {
                    Ok(window) => Some(window.model),
                    Err(_) => {
                        let prepared = SessionModelFallback::Initial
                            .scope(&context, api.prepare_call(None, None))
                            .await
                            .ok()?;
                        Some(prepared.model_info.model.clone())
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

    /// 早退路径（未发出压缩请求）上清除进行中标记。
    fn finish_early(&self, session_id: &SessionId) {
        self.sessions().finish(session_id, "", false);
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
            .emit::<CompactionStartedEvent>(CompactionStarted {
                session_id: session_id.clone(),
                operation_id: operation_id.to_owned(),
                trigger: CompactTrigger::Reactive,
            })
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
            .emit::<CompactionDeltaEvent>(CompactionDelta {
                session_id: session_id.clone(),
                operation_id: operation_id.to_owned(),
                text: text.to_owned(),
            })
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
            .emit::<CompactionEndedEvent>(CompactionEnded {
                session_id: session_id.clone(),
                operation_id: operation_id.to_owned(),
                message_id: None,
                reason,
                trigger: CompactTrigger::Reactive,
                recent: None,
                error,
                pre_tokens: None,
                post_tokens: None,
                summary_text,
            })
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
