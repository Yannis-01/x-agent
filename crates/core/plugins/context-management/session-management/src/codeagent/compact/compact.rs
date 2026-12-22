use context_management_contracts::session::MessageExt;
use std::collections::BTreeMap;
use std::future::Future;
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

use context_management_contracts::BoxFuture;
use context_management_contracts::DecisionAction;
use context_management_contracts::QuerySource;
use context_management_contracts::context::service::ContextService;
use context_management_contracts::session::service::SessionService;
use context_management_contracts::session::{
    BoundaryMessage, ConversationMessage, Message, MessageBlock, MessageHead, MessageId,
    MessageRange, MessageRevision, MessageView, MessageWriteError, ReplaceMessageError,
    SessionError,
};
use context_management_contracts::session::{ConversationMessageExt, MessageHeadExt};
use context_management_contracts::session_management::compact::compact_prepare::PrefixFingerprint;
use context_management_contracts::session_management::compact::{
    CleanupReason, CompactApi, CompactCompletedArgs, CompactDirection, CompactEngine, CompactError,
    CompactManualRequestedArgs, CompactManualRequestedDecision, CompactRequest,
    CompactResultOrigin, CompactSummary, CompactTrigger, CompactionCommitted, CompactionDelta,
    CompactionEndReason, CompactionEnded, CompactionFailure, CompactionResult, CompactionStarted,
    PostCompactDecision, PreCompactDecision, PreCompactPayload,
};
use context_management_contracts::session_management::service::compact::{
    CompactCompletedEvent, CompactManualRequestedEvent, CompactPostCompactEvent,
    CompactPreCompactEvent, CompactionDeltaEvent, CompactionEndedEvent, CompactionStartedEvent,
};
use context_management_contracts::session_management::transcript::OperationId;
use cordis_plugin_sdk::{CallbackError, PluginRunContext};
use core_contracts::{CancellationToken, ModelRef, SessionId};
use sha2::{Digest, Sha256};
use tracing::Instrument;
use uuid::Uuid;

use crate::codeagent::compact_llm::prompt::full_compact_prompt;
use crate::codeagent::context::adapter_messages;
use crate::codeagent::event_envelope::{envelope_for, public_envelope_for};

mod post_compact;
mod publish;
mod usage;

const LOG_TARGET: &str = "codeagent_compact";
const COMMIT_RETRIES: usize = 40;
const COMMIT_RETRY_DELAY: Duration = Duration::from_millis(50);

/// 获取会话上下文，调用已注册的压缩引擎，并记录摘要生成结果。
#[derive(Clone)]
pub struct Compact {
    engine: Arc<OnceLock<Box<dyn CompactEngine>>>,
    run: PluginRunContext,
}

impl Compact {
    pub fn new(run: PluginRunContext) -> Self {
        Self {
            engine: Arc::new(OnceLock::new()),
            run,
        }
    }

    /// 压缩前确认会话存在，并在需要时恢复登记。
    ///
    /// 存在性走会话端口：不存在的会话直接 `SessionNotFound`，不再靠「读消息失败再 open」的
    /// 补丁推断。服务重启后旧会话只存在于转录里，判定为存在但未登记时再 `open` 一次（幂等），
    /// 后续按消息视图压缩才有登记条目可用。
    async fn ensure_session_open(&self, session_id: &SessionId) -> Result<(), CompactError> {
        let session = self.run.get::<SessionService>().map_err(|error| {
            CompactError::Engine(format!("session service unavailable: {error}"))
        })?;
        let sid = session_id.clone();
        let exists = session
            .call_async(move |service, _| async move { service.api.session_exists(&sid).await })
            .await
            .map_err(|error| CompactError::Engine(format!("session read failed: {error}")))?
            .map_err(map_session_error)?;
        if !exists {
            return Err(CompactError::SessionNotFound);
        }
        let sid = session_id.clone();
        session
            .call_async(move |service, _| async move {
                service.api.open_session(&sid, None, None).await
            })
            .await
            .map_err(|error| CompactError::Engine(format!("session restore failed: {error}")))?
            .map_err(map_session_error)?;
        Ok(())
    }

    async fn session_messages(&self, session_id: &SessionId) -> Result<MessageView, CompactError> {
        let session = self.run.get::<SessionService>().map_err(|error| {
            CompactError::Engine(format!("session service unavailable: {error}"))
        })?;
        let sid = session_id.clone();
        session
            .call_async(
                move |service, _| async move { service.api.get_session_messages(&sid, None) },
            )
            .await
            .map_err(|error| CompactError::Engine(format!("session read failed: {error}")))?
            .map_err(map_session_error)
    }

    /// 引擎产摘要后，把摘要和压缩边界写回会话；写入使用读取时的修订做乐观校验。
    ///
    /// `taken_over` 为手动压缩被响应式路径接管后给出的结果：给出时跳过 `pre/compact`、
    /// 压缩触发 hook 与引擎调用，其余步骤不变。
    async fn compact_and_commit(
        &self,
        session_id: &SessionId,
        request: CompactRequest,
        operation_id: &str,
        taken_over: Option<Box<CompactionResult>>,
    ) -> Result<CompactionCommitted, CompactError> {
        check_request(request.deadline, &request.cancellation)?;
        self.ensure_session_open(session_id).await?;
        let CompactRequest {
            operation_id: _,
            trigger,
            custom_instructions,
            message_id,
            direction,
            model,
            deadline,
            cancellation,
        } = request;
        let session = self.run.get::<SessionService>().map_err(|error| {
            CompactError::Engine(format!("session service unavailable: {error}"))
        })?;
        let view = self.session_messages(session_id).await?;
        if view.messages.len() < 2 {
            return Err(CompactError::NotEnoughMessages);
        }
        let (start, end) = compaction_range(&view.messages, direction, message_id.as_ref())?;
        let mut candidate = self
            .select_candidate(
                session_id,
                &view,
                taken_over,
                CompactionScope {
                    operation_id,
                    trigger,
                    custom_instructions,
                    message_id,
                    direction,
                    model: model.clone(),
                    deadline,
                    cancellation,
                },
                (start, end),
            )
            .await?;
        // 候选结果先按替换区间补齐 token 计数并写入摘要 usage 锚点，post/compact 的载荷
        // 因此能看到非零的三项计数字段；post/compact 替换结果后按替换后的结果重算。
        if let Ok(candidate_end) = replace_end(&view.messages, start, end, &candidate) {
            self.account_result(
                session_id,
                &view.messages,
                start,
                candidate_end,
                &mut candidate,
                &model,
            )
            .await;
        }
        // 候选结果已出、尚未落库：`post/compact` 可以丢弃，也可以直接替换这份结果。
        let post_decision = self
            .run
            .context()
            .waterfall::<CompactPostCompactEvent, _, _>(
                post_compact::success_payload(
                    session_id,
                    view.messages.clone(),
                    model.clone(),
                    trigger,
                    candidate.clone(),
                ),
                |_payload| async move {
                    Ok::<_, CallbackError>(PostCompactDecision {
                        action: DecisionAction::Final,
                        result_override: None,
                        autocontinue_enabled: true,
                    })
                },
            )
            .await
            .map_err(|error| {
                CompactError::Engine(format!("post/compact hook failed: {error:?}"))
            })?;
        if post_decision.action == DecisionAction::Abort {
            return Err(CompactError::Aborted);
        }
        let autocontinue = post_decision.autocontinue_enabled;
        let overridden = post_decision.result_override.is_some();
        let mut result = post_decision.result_override.unwrap_or(candidate);
        // 提交区间是请求区间，或收窄到结果记录的替换终点：摘要只覆盖到生成时的最后一条消息，
        // 生成期间追加的消息落在区间之外、原样保留。锚点已不在区间时按区间错误结束，不静默
        // 扩大到最新终点。被压缩条数与是否保留尾段都按提交区间计算。
        let end = replace_end(&view.messages, start, end, &result)?;
        if overridden {
            self.account_result(session_id, &view.messages, start, end, &mut result, &model)
                .await;
        }
        let range = MessageRange {
            start: view.messages[start].head().id.clone(),
            end: view.messages[end].head().id.clone(),
        };
        // 边界事件的载荷信息：触发来源、压缩前 token 数、被压缩条数与是否保留尾段。
        let trigger_for_boundary = result.trigger;
        let pre_tokens = if result.pre_compact_token_count > 0 {
            result.pre_compact_token_count
        } else {
            self.pre_compact_tokens(session_id)
                .await
                .unwrap_or(result.pre_compact_token_count)
        };
        let preserved_segment = view.messages.len() > end + 1;
        let messages_summarized = range_size(start, end);
        // 本次压缩实际使用的操作标识：以结果里的边界消息为准。预备摘要与手动接管的结果由
        // 插件以各自新生成的操作标识构造边界与摘要消息，与原请求的操作标识不同；回执、
        // 事件与 v2 摘要接口都靠它找到会话里实际写入的摘要消息。
        let operation_id = result_operation_id(&result);
        let mut messages = Vec::with_capacity(1 + result.summary_messages.len());
        messages.push(result.boundary_marker.clone());
        messages.extend(result.summary_messages.iter().cloned());
        // 修订冲突次数：每次压缩只汇总一条，不在每次 sleep 时逐次记录。
        let mut conflicts = 0_u64;
        for attempt in 0..=COMMIT_RETRIES {
            // 正常回合可能在摘要生成期间继续追加消息：提交区间已由结果里的替换终点钉在生成
            // 时的最后一条消息上，追加的消息不在区间内，重试只处理写入仲裁冲突。
            let current = self.session_messages(session_id).await?;
            let expected = current.revision.clone();
            let sid = session_id.clone();
            let range = range.clone();
            let messages = messages.clone();
            let replaced = session
                .call_async(move |service, _| {
                    let range = range.clone();
                    let messages = messages.clone();
                    async move {
                        service
                            .api
                            .replace_message(&sid, range, messages, Some(expected))
                            .await
                    }
                })
                .await
                .map_err(|error| CompactError::Engine(format!("session write failed: {error}")))?
                .map_err(map_replace_error);
            match replaced {
                Ok(_) => break,
                Err(CompactError::RevisionConflict) if attempt < COMMIT_RETRIES => {
                    conflicts += 1;
                    tokio::time::sleep(COMMIT_RETRY_DELAY).await;
                }
                Err(error) => {
                    log_commit_retries(session_id, &operation_id, conflicts);
                    return Err(error);
                }
            }
        }
        log_commit_retries(session_id, &operation_id, conflicts);

        let sid = session_id.clone();
        let committed = session
            .call_async(
                move |service, _| async move { service.api.get_session_messages(&sid, None) },
            )
            .await
            .map_err(|error| CompactError::Engine(format!("session read failed: {error}")))?
            .map_err(map_session_error)?;
        Ok(CompactionCommitted {
            revision: committed.revision,
            operation_id,
            // 线上摘要正文：与 /message 里同一条摘要消息的正文逐字一致，
            // 客户端（TUI）靠逐字比对把 SSE 摘要对回已落库的消息。
            // 取实际写入的摘要消息正文：`post/compact` 替换结果时事件与回执跟着替换后的正文走。
            summary_text: wire_summary_of(&result),
            trigger: trigger_for_boundary,
            pre_tokens,
            messages_summarized,
            preserved_segment,
            autocontinue,
        })
    }

    /// 压缩前的上下文 token 数：优先取 token 计量插件给出的一次真实用量，
    /// 取不到时由调用方退回引擎候选结果里的计数。
    async fn pre_compact_tokens(&self, session_id: &SessionId) -> Option<u64> {
        let context_service = self.run.service_snapshot::<ContextService>().ok()?;
        let usage = context_service
            .api
            .get_usage(session_id, None)
            .await
            .ok()??;
        Some(usage.input_tokens)
    }

    /// 发布 `compact/manual-requested`，取得响应式路径对手动压缩的接管情况。
    ///
    /// 定向压缩（带 `message_id` 或 `direction`）不发布该事件：摘要按全部可压缩消息生成，
    /// 与定向区间不一致，这类请求一律走默认路径。
    async fn ask_manual_requested(
        &self,
        session_id: &SessionId,
        custom_instructions: &Option<String>,
        directed: bool,
    ) -> ManualTakeover {
        if directed {
            return ManualTakeover::NotTaken;
        }
        let decision = self
            .run
            .context()
            .waterfall::<CompactManualRequestedEvent, _, _>(
                CompactManualRequestedArgs {
                    session_id: session_id.clone(),
                    trigger: CompactTrigger::Manual,
                    custom_instructions: custom_instructions.clone(),
                    interceptable: true,
                },
                |_| async move { Ok::<_, CallbackError>(CompactManualRequestedDecision::Continue) },
            )
            .await;
        match decision {
            Ok(CompactManualRequestedDecision::UseCompactionResult(result)) => {
                ManualTakeover::Taken(result)
            }
            Ok(CompactManualRequestedDecision::Continue) => ManualTakeover::NotTaken,
            Ok(CompactManualRequestedDecision::TakeoverFailed { error_code, reason }) => {
                // 日志只记错误种类，不记原因正文。
                agent_telemetry::event!(
                    Warn,
                    "compact_manual_takeover_failed",
                    session_id = &session_id,
                );
                tracing::warn!(
                    target: LOG_TARGET,
                    session_id = %session_id,
                    error_code = if error_code == ABORTED_CODE { ABORTED_CODE } else { "takeover_failed" },
                    "compact_manual_takeover_failed"
                );
                ManualTakeover::Failed(takeover_error_from_decision(&error_code, &reason))
            }
            Err(_) => {
                // 事件链本身失败（其它订阅方返回错误）：这次手动压缩按失败结束，错误正文不带入。
                agent_telemetry::event!(
                    Warn,
                    "compact_manual_takeover_failed",
                    session_id = &session_id,
                );
                tracing::warn!(
                    target: LOG_TARGET,
                    session_id = %session_id,
                    error_code = "hook_failed",
                    "compact_manual_takeover_failed"
                );
                agent_telemetry::event!(
                    Debug,
                    "compact_manual_requested_hook_failed",
                    session_id = &session_id,
                );
                tracing::debug!(
                    target: LOG_TARGET,
                    session_id = %session_id,
                    "error.type" = "hook",
                    "compact_manual_requested_hook_failed"
                );
                ManualTakeover::Failed(CompactError::Engine(TAKEOVER_UNSUCCESSFUL.to_owned()))
            }
        }
    }

    /// 被接管的手动压缩提交成功后，发布 `trigger=Reactive` 的 `delta` 与成功的 `ended`。
    ///
    /// 操作标识取接管结果的标识，与响应式插件在生成摘要前发布的 `started` 相同。
    fn publish_taken_over_success(&self, session_id: &SessionId, committed: &CompactionCommitted) {
        let summary_text = committed.summary_text.clone();
        if let Err(_publish) =
            self.run
                .context()
                .emit::<CompactionDeltaEvent>(public_envelope_for::<CompactionDeltaEvent, _>(
                    session_id,
                    CompactionDelta {
                        operation_id: committed.operation_id.clone(),
                        text: summary_text.clone(),
                    },
                ))
        {
            agent_telemetry::event!(Warn, "compaction_delta_publish_failed");
            tracing::warn!(target: LOG_TARGET, { "error.type" = "publish" }, "compaction_delta_publish_failed");
        }
        if let Err(_publish) =
            self.run
                .context()
                .emit::<CompactionEndedEvent>(public_envelope_for::<CompactionEndedEvent, _>(
                    session_id,
                    CompactionEnded {
                        operation_id: committed.operation_id.clone(),
                        message_id: None,
                        reason: CompactionEndReason::Auto,
                        trigger: CompactTrigger::Reactive,
                        recent: recent_interaction_trace(&summary_text),
                        error: None,
                        pre_tokens: None,
                        post_tokens: None,
                        summary_text: Some(summary_text),
                    },
                ))
        {
            agent_telemetry::event!(Warn, "compaction_ended_publish_failed");
            tracing::warn!(
                target: LOG_TARGET,
                operation_id = %committed.operation_id,
                "error.type" = "publish",
                "compaction_ended_publish_failed"
            );
        }
    }

    /// 被接管的手动压缩提交失败或被丢弃时，补发 `trigger=Reactive` 的 `ended`。
    ///
    /// 响应式插件已在生成摘要前以同一操作标识发布 `started`；这里使开始与结束事件成对，不发
    /// `delta`。中止的原因记 `Aborted` 且不带错误信息，其余失败带错误种类。
    fn publish_taken_over_failure(
        &self,
        session_id: &SessionId,
        takeover_operation_id: &str,
        error: &CompactError,
    ) {
        let (reason, error) = match error {
            CompactError::Aborted => (CompactionEndReason::Aborted, None),
            // 只记错误种类：`Engine` 变体的正文不进事件。
            failure => (
                CompactionEndReason::Auto,
                Some(compact_error_kind(failure).to_owned()),
            ),
        };
        if let Err(_publish) =
            self.run
                .context()
                .emit::<CompactionEndedEvent>(public_envelope_for::<CompactionEndedEvent, _>(
                    session_id,
                    CompactionEnded {
                        operation_id: takeover_operation_id.to_owned(),
                        message_id: None,
                        reason,
                        trigger: CompactTrigger::Reactive,
                        recent: None,
                        error,
                        pre_tokens: None,
                        post_tokens: None,
                        summary_text: None,
                    },
                ))
        {
            agent_telemetry::event!(Warn, "compaction_ended_publish_failed");
            tracing::warn!(
                target: LOG_TARGET,
                operation_id = %takeover_operation_id,
                "error.type" = "publish",
                "compaction_ended_publish_failed"
            );
        }
    }

    /// 发布 `session-management/compact/completed`：成功、失败、中止各在收尾处发布一次。
    ///
    /// 发布失败只记录一条 warn 日志，不影响压缩请求的返回值。
    fn publish_completed(
        &self,
        session_id: &SessionId,
        operation_id: &str,
        trigger: CompactTrigger,
        outcome: &Result<CompactionCommitted, CompactError>,
    ) {
        let (reason, revision) = match outcome {
            Ok(committed) => (CleanupReason::CompactCompleted, committed.revision.clone()),
            Err(_) => (
                CleanupReason::ErrorRecovery,
                MessageRevision {
                    revision_id: String::new(),
                },
            ),
        };
        if let Err(_publish) = self
            .run
            .context()
            .emit::<CompactCompletedEvent>(envelope_for::<CompactCompletedEvent, _>(
                session_id,
                CompactCompletedArgs {
                    operation_id: operation_id.to_owned(),
                    reason,
                    trigger,
                    query_source: QuerySource("compact".to_owned()),
                    revision,
                },
            ))
        {
            agent_telemetry::event!(
                Warn,
                "compact_completed_publish_failed",
                session_id = &session_id,
            );
            tracing::warn!(
                target: LOG_TARGET,
                session_id = %session_id,
                operation_id,
                "error.type" = "publish",
                "compact_completed_publish_failed"
            );
        }
    }

    /// 手动压缩开始时发布 `compaction/started`（auto 路径由 compact-auto 自己发布）。
    fn publish_started(&self, session_id: &SessionId, operation_id: &str, trigger: CompactTrigger) {
        if let Err(_publish) =
            self.run
                .context()
                .emit::<CompactionStartedEvent>(public_envelope_for::<CompactionStartedEvent, _>(
                    session_id,
                    CompactionStarted {
                        operation_id: operation_id.to_owned(),
                        trigger,
                    },
                ))
        {
            agent_telemetry::event!(Warn, "compaction_started_publish_failed");
            tracing::warn!(target: LOG_TARGET, { "error.type" = "publish" }, "compaction_started_publish_failed");
        }
    }

    /// 手动压缩的终态发布 `compaction/ended`：成功带摘要正文，失败带 `error`，
    /// 取消统一记 `aborted`（终态原因只有 auto/aborted 两种，失败明细在 `error` 里）。
    fn publish_ended(
        &self,
        session_id: &SessionId,
        operation_id: &str,
        outcome: &Result<CompactionCommitted, CompactError>,
        trigger: CompactTrigger,
    ) {
        let (reason, error, summary_text) = match outcome {
            Ok(committed) => (
                CompactionEndReason::Auto,
                None,
                Some(committed.summary_text.clone()),
            ),
            Err(CompactError::Aborted) => (CompactionEndReason::Aborted, None, None),
            Err(failure) => (
                CompactionEndReason::Auto,
                Some(format!("{failure:?}")),
                None,
            ),
        };
        // 成功时先发一条全文 delta（与 compact-auto 一致：不做真实增量，
        // 提交完成后把整段摘要作为单条 delta 推送），再发 ended。
        if let Some(text) = &summary_text
            && let Err(_publish) =
                self.run
                    .context()
                    .emit::<CompactionDeltaEvent>(public_envelope_for::<CompactionDeltaEvent, _>(
                        session_id,
                        CompactionDelta {
                            operation_id: operation_id.to_owned(),
                            text: text.clone(),
                        },
                    ))
        {
            agent_telemetry::event!(Warn, "compaction_delta_publish_failed");
            tracing::warn!(target: LOG_TARGET, { "error.type" = "publish" }, "compaction_delta_publish_failed");
        }
        let recent = summary_text.as_deref().and_then(recent_interaction_trace);
        if let Err(_publish) =
            self.run
                .context()
                .emit::<CompactionEndedEvent>(public_envelope_for::<CompactionEndedEvent, _>(
                    session_id,
                    CompactionEnded {
                        operation_id: operation_id.to_owned(),
                        message_id: None,
                        reason,
                        trigger,
                        recent,
                        error,
                        pre_tokens: None,
                        post_tokens: None,
                        summary_text,
                    },
                ))
        {
            agent_telemetry::event!(Warn, "compaction_ended_publish_failed");
            tracing::warn!(target: LOG_TARGET, { "error.type" = "publish" }, "compaction_ended_publish_failed");
        }
    }
}

/// 手动压缩 hook 的接管情况。
enum ManualTakeover {
    /// 未被接管：走默认压缩路径。
    NotTaken,
    /// 已被接管并生成摘要：以给出的结果提交，跳过 `pre/compact` 与压缩引擎。
    Taken(Box<CompactionResult>),
    /// 已被接管但未成功（失败或中止）：这次手动压缩直接结束，不回退到默认路径。
    Failed(CompactError),
}

/// 还原不出错误来源时使用的固定错误正文。
const TAKEOVER_UNSUCCESSFUL: &str =
    "manual compaction was taken over by the reactive path but did not succeed";

/// 把「已接管但未成功」的决策还原为压缩错误。
///
/// `error_code` 为 `aborted` 时是中止，其余按失败处理，错误正文取错误种类名（不带正文）。
fn takeover_error_from_decision(error_code: &str, reason: &str) -> CompactError {
    if error_code == ABORTED_CODE {
        CompactError::Aborted
    } else {
        CompactError::Engine(reason.to_owned())
    }
}

/// 中止的错误码：决策里用它表示「已接管但被中止」。
const ABORTED_CODE: &str = "aborted";

/// 一次压缩候选结果的生成参数：由请求与消息快照推导，供候选生成各步骤共用。
struct CompactionScope<'a> {
    operation_id: &'a str,
    trigger: CompactTrigger,
    custom_instructions: Option<String>,
    message_id: Option<MessageId>,
    direction: Option<CompactDirection>,
    model: ModelRef,
    deadline: Instant,
    cancellation: CancellationToken,
}

impl Compact {
    /// 取得候选压缩结果：手动接管的结果直接采用；否则先经 `pre/compact`（可直接给出结果，如
    /// 预备摘要），没有给出时调用压缩引擎。
    async fn select_candidate(
        &self,
        session_id: &SessionId,
        view: &MessageView,
        taken_over: Option<Box<CompactionResult>>,
        scope: CompactionScope<'_>,
        range: (usize, usize),
    ) -> Result<CompactionResult, CompactError> {
        if let Some(mut result) = taken_over {
            // 手动压缩被响应式路径接管：提交区间按默认规则选取，被压缩条数取实际值。
            // 接管结果的提交票据（操作标识与生成摘要时的会话修订）由接管方填写，提交步骤在
            // 每次写入前核对目标修订号（见 `commit_ticket::verify_commit_ticket`）。
            result.messages_summarized = range_size(range.0, range.1);
            return Ok(*result);
        }
        match self.pre_candidate(session_id, view, &scope, range).await? {
            PreOutcome::Provided(result) => Ok(*result),
            PreOutcome::Engine(custom_instructions) => {
                match self
                    .engine_candidate(session_id, &scope, custom_instructions, view, range)
                    .await
                {
                    Ok(result) => Ok(result),
                    Err(error) => {
                        // 引擎阶段失败或被取消：`pre/compact` 已经发布，以带失败原因的
                        // `post/compact` 收尾后返回原始错误。
                        self.publish_post_compact_failure(
                            session_id,
                            &view.messages,
                            &scope,
                            &error,
                        )
                        .await;
                        Err(error)
                    }
                }
            }
        }
    }

    /// 引擎跑之前把选择权交给插件：`pre/compact` 可以中止、改写摘要指令，或直接给出压缩结果。
    async fn pre_candidate(
        &self,
        session_id: &SessionId,
        view: &MessageView,
        scope: &CompactionScope<'_>,
        range: (usize, usize),
    ) -> Result<PreOutcome, CompactError> {
        let (start, end) = range;
        let pre_decision = self
            .run
            .context()
            .waterfall::<CompactPreCompactEvent, _, _>(
                PreCompactPayload {
                    session_id: session_id.clone(),
                    messages: view.messages.clone(),
                    model: scope.model.clone(),
                    trigger: scope.trigger,
                    custom_instructions: scope.custom_instructions.clone(),
                    query_source: QuerySource("compact".to_owned()),
                },
                |payload| async move {
                    Ok::<_, CallbackError>(PreCompactDecision {
                        action: DecisionAction::Final,
                        custom_instructions_override: payload.custom_instructions,
                        provided_result: None,
                    })
                },
            )
            .await
            .map_err(|error| CompactError::Engine(format!("pre/compact hook failed: {error:?}")))?;
        if pre_decision.action == DecisionAction::Abort {
            return Err(CompactError::Aborted);
        }
        // 直接给出的结果只在替换终点落在请求区间内时采用，否则与没有给出结果一样交给压缩引擎。
        let provided = pre_decision
            .provided_result
            .filter(|result| replace_until_adoptable(&view.messages, start, end, result));
        if let Some(mut provided) = provided {
            // `pre/compact` 直接给出结果（如预备摘要）：被压缩条数取提交区间的实际值，其余由
            // 给出方构造。
            provided.messages_summarized =
                range_size(start, replace_end(&view.messages, start, end, &provided)?);
            // 入参没有操作标识字段，给出方只能用自己的标识构造边界与摘要消息。这里以本次请求
            // 的操作标识重建这两条消息，摘要正文取 `raw_summary`：触发方用请求标识发布的过程事件、
            // 回执与写入会话的摘要消息因此使用同一个标识。
            provided.boundary_marker = boundary_message(scope.operation_id);
            provided.summary_messages =
                vec![summary_message(scope.operation_id, &provided.raw_summary)];
            // 结果的来源决定下游订阅方是否还有撤销机会：预备摘要在事件链中途给出决策即结束
            // 事件链，排在它后面的订阅方不会运行，主流程只能按「结果已锁定」处理。
            agent_telemetry::event!(
                Debug,
                "compact_provided_result_selected",
                session_id = &session_id,
            );
            tracing::debug!(
                target: LOG_TARGET,
                session_id = %session_id,
                result_origin = ?provided.origin,
                downstream_can_revoke = downstream_can_revoke(provided.origin),
                "compact_provided_result_selected"
            );
            return Ok(PreOutcome::Provided(Box::new(provided)));
        }
        let custom_instructions = pre_decision
            .custom_instructions_override
            .or_else(|| scope.custom_instructions.clone());
        Ok(PreOutcome::Engine(custom_instructions))
    }

    /// 调用压缩引擎生成候选结果，供 `pre/compact` 没有直接给出结果时使用。
    async fn engine_candidate(
        &self,
        session_id: &SessionId,
        scope: &CompactionScope<'_>,
        custom_instructions: Option<String>,
        view: &MessageView,
        range: (usize, usize),
    ) -> Result<CompactionResult, CompactError> {
        let (start, end) = range;
        // 预备摘要在 `pre/compact` 上交付：未命中时直接调用压缩引擎。
        let engine_request = CompactRequest {
            operation_id: scope.operation_id.to_owned(),
            trigger: scope.trigger,
            custom_instructions,
            message_id: scope.message_id.clone(),
            direction: scope.direction,
            model: scope.model.clone(),
            deadline: scope.deadline,
            cancellation: scope.cancellation.clone(),
        };
        let summary = self.run_engine(session_id, engine_request).await?;
        check_request(scope.deadline, &scope.cancellation)?;
        Ok(CompactionResult {
            boundary_marker: boundary_message(scope.operation_id),
            summary_messages: vec![summary_message(scope.operation_id, &summary.text)],
            attachments: Vec::new(),
            hook_results: Vec::new(),
            // 摘要只覆盖生成时的区间终点，之后追加的消息保留。
            replace_until: Some(view.messages[end].head().id.clone()),
            pre_compact_token_count: 0,
            post_compact_token_count: 0,
            true_post_compact_token_count: 0,
            summary_output_tokens: summary.output_tokens,
            trigger: scope.trigger,
            messages_summarized: range_size(start, end),
            direction: scope.direction,
            raw_summary: summary.text,
            // 引擎路径没有生成时的会话快照，票据留空即不核对修订号。
            commit_ticket: None,
            origin: CompactResultOrigin::Engine,
        })
    }
}

/// `pre/compact` 之后的去向：直接采用它给出的结果，或带着生效的摘要指令调用压缩引擎。
/// 结果类型远大于指令，装箱以免整个枚举按它对齐。
enum PreOutcome {
    Provided(Box<CompactionResult>),
    Engine(Option<String>),
}

/// 区间内的消息条数。
fn range_size(start: usize, end: usize) -> u32 {
    (end - start + 1) as u32
}

/// 直接给出的结果能否按请求提交：没有指定替换终点，或指定的消息在请求区间内。
fn replace_until_adoptable(
    messages: &[Message],
    start: usize,
    end: usize,
    result: &CompactionResult,
) -> bool {
    result.replace_until.as_ref().is_none_or(|until| {
        messages[start..=end]
            .iter()
            .any(|message| &message.head().id == until)
    })
}

/// 结果的提交区间终点：结果钉住了替换终点时为它在区间内的下标，否则为请求区间的终点。
///
/// 钉住的终点已不在区间里（会话被回退、重写或定向区间变化）时返回区间错误：静默退回最新
/// 终点会把摘要没见过的消息一并替换掉。
fn replace_end(
    messages: &[Message],
    start: usize,
    end: usize,
    result: &CompactionResult,
) -> Result<usize, CompactError> {
    let Some(until) = result.replace_until.as_ref() else {
        return Ok(end);
    };
    messages[start..=end]
        .iter()
        .position(|message| &message.head().id == until)
        .map(|index| start + index)
        .ok_or_else(|| CompactError::ValidationFailed(REPLACE_ANCHOR_MISSING.to_owned()))
}

/// 结果钉住的替换终点已不在提交区间内时的错误正文（不含会话内容）。
const REPLACE_ANCHOR_MISSING: &str = "compact replace anchor missing";

/// 下游订阅方是否还有机会撤销这次压缩：预备摘要在事件链中途交付后，排在后面的订阅方不再运行。
fn downstream_can_revoke(origin: CompactResultOrigin) -> bool {
    matches!(origin, CompactResultOrigin::Engine)
}

/// 从摘要正文里切出第 12 节（近期交互轨迹），供 wire 的 `recent` 字段使用。
fn recent_interaction_trace(summary: &str) -> Option<String> {
    const HEADING: &str = "12. Recent Interaction Trace:";
    let start = summary.find(HEADING)? + HEADING.len();
    let trace = summary[start..].trim();
    (!trace.is_empty()).then(|| trace.to_owned())
}

impl CompactApi for Compact {
    fn request_compaction<'a>(
        &'a self,
        session_id: &'a SessionId,
        request: CompactRequest,
    ) -> BoxFuture<'a, Result<CompactionCommitted, CompactionFailure>> {
        let operation_id = request.operation_id.clone();
        let trigger = request.trigger;
        let span = tracing::info_span!(
            target: LOG_TARGET,
            "request_compaction",
            session_id = %session_id,
            operation_id = %operation_id,
            trigger = ?request.trigger,
            direction = ?request.direction,
        );
        Box::pin(
            async move {
                agent_telemetry::event!(Info, "compaction_requested");
                tracing::info!(target: LOG_TARGET, "compaction_requested");
                // 会话不存在时先失败：`compact/manual-requested` 与 `compaction/started|ended`
                // 都不该为一个不存在的会话发布，隐藏的 `open` 副作用也不该发生。
                if let Err(error) = self.ensure_session_open(session_id).await {
                    return Err(compaction_failure(error, operation_id));
                }
                let manual = trigger == CompactTrigger::Manual;
                // 手动入口（/compact、HTTP summarize）自己不发布 compaction/started|ended，
                // 由主流程在这里补上；auto 路径在 compact-auto 里成套发布，避免重复。
                // 手动压缩在发布 `compaction/started` 之前先发布 `compact/manual-requested`：
                // 被响应式路径接管时不发布手动触发的过程事件，只把接管的结果交给提交步骤。
                let takeover = if manual {
                    self.ask_manual_requested(
                        session_id,
                        &request.custom_instructions,
                        request.direction.is_some() || request.message_id.is_some(),
                    )
                    .await
                } else {
                    ManualTakeover::NotTaken
                };
                // 接管未成功（`Failed`）同样算已接管：响应式插件已为这次压缩发布过 `started`
                // 与带错误的 `ended`，主流程不再发布手动触发的 `started` 与 `ended`。
                let taken_over = !matches!(takeover, ManualTakeover::NotTaken);
                let committed_by_takeover = matches!(takeover, ManualTakeover::Taken(_));
                // 被接管并生成了摘要：响应式插件已用接管结果的操作标识发布过 `started`。提交成功
                // 时主流程以同一标识发布成功的 `delta` 与 `ended`；提交失败或结果在提交前被丢弃
                // 时在这里补发一条带错误的 `ended`，使每次被接管的压缩都有成对的开始与结束事件。
                let mut takeover_operation_id = None;
                let outcome = match takeover {
                    // 已被接管但未成功：这次手动压缩直接以失败或中止结束。不回退到默认路径
                    // 再压缩一次，不替换会话消息，也不发布手动触发的 `started` 与 `ended`。
                    ManualTakeover::Failed(error) => Err(error),
                    ManualTakeover::Taken(result) => {
                        takeover_operation_id = Some(result_operation_id(&result));
                        self.compact_and_commit(session_id, request, &operation_id, Some(result))
                            .await
                    }
                    ManualTakeover::NotTaken => {
                        self.publish_started(session_id, &operation_id, trigger);
                        self.compact_and_commit(session_id, request, &operation_id, None)
                            .await
                    }
                };
                if let (Some(takeover_id), Err(error)) =
                    (takeover_operation_id.as_deref(), &outcome)
                {
                    self.publish_taken_over_failure(session_id, takeover_id, error);
                }
                if manual && !taken_over {
                    self.publish_ended(session_id, &operation_id, &outcome, trigger);
                }
                match &outcome {
                    Ok(committed) => {
                        self.publish_committed(session_id, &committed.operation_id, committed)
                            .await;
                        // 被接管的手动压缩：成功的 `delta` 与 `ended` 推迟到提交成功之后，
                        // 与 `started` 使用接管结果的操作标识。
                        if committed_by_takeover {
                            self.publish_taken_over_success(session_id, committed);
                        }
                    }
                    Err(CompactError::Aborted) => {
                        agent_telemetry::event!(Info, "compaction_aborted");
                        tracing::info!(target: LOG_TARGET, "compaction_aborted");
                    }
                    Err(error) => {
                        // 日志只记错误种类：`Engine` 变体的正文不进日志属性。
                        agent_telemetry::event!(Warn, "compaction_failed");
                        tracing::warn!(
                            target: LOG_TARGET,
                            error_kind = compact_error_kind(error),
                            "compaction_failed"
                        );
                    }
                }
                // 完成通知与回执使用同一个操作标识：成功时为实际写入摘要消息的标识。
                let completed_operation_id = match &outcome {
                    Ok(committed) => committed.operation_id.clone(),
                    Err(_) => operation_id.clone(),
                };
                self.publish_completed(session_id, &completed_operation_id, trigger, &outcome);
                outcome.map_err(|error| compaction_failure(error, operation_id))
            }
            .instrument(span),
        )
    }

    fn generate_summary<'a>(
        &'a self,
        session_id: &'a SessionId,
        request: CompactRequest,
    ) -> BoxFuture<'a, Result<CompactSummary, CompactError>> {
        let span = tracing::info_span!(
            target: LOG_TARGET,
            "generate_summary",
            session_id = %session_id,
            operation_id = %uuid::Uuid::new_v4(),
            trigger = ?request.trigger,
            direction = ?request.direction,
        );
        Box::pin(self.generate(session_id, request).instrument(span))
    }

    fn register_engine(&self, engine: Box<dyn CompactEngine>) -> Result<(), CompactError> {
        match self.engine.set(engine) {
            Ok(()) => Ok(()),
            Err(_) => {
                agent_telemetry::event!(Warn, "compaction_engine_already_registered");
                tracing::warn!(target: LOG_TARGET, "compaction_engine_already_registered");
                Err(CompactError::EngineAlreadyRegistered)
            }
        }
    }
}

impl Compact {
    async fn generate(
        &self,
        session_id: &SessionId,
        request: CompactRequest,
    ) -> Result<CompactSummary, CompactError> {
        check_request(request.deadline, &request.cancellation)?;
        agent_telemetry::event!(Info, "compaction_summary_started");
        tracing::info!(target: LOG_TARGET, "compaction_summary_started");
        let started = Instant::now();
        let result = self.run_engine(session_id, request).await;
        agent_telemetry::event!(Info, "compaction_summary_finished");
        tracing::info!(
            target: LOG_TARGET,
            duration_ms = started.elapsed().as_millis() as u64,
            ok = result.is_ok(),
            "compaction_summary_finished",
        );
        result
    }

    async fn run_engine(
        &self,
        session_id: &SessionId,
        options: CompactRequest,
    ) -> Result<CompactSummary, CompactError> {
        self.ensure_session_open(session_id).await?;
        let engine = self.engine.get().ok_or_else(|| {
            agent_telemetry::event!(Warn, "compaction_engine_unavailable");
            tracing::warn!(target: LOG_TARGET, "compaction_engine_unavailable");
            CompactError::Engine("no compaction engine registered".to_string())
        })?;
        agent_telemetry::event!(Info, "compaction_context_started");
        tracing::info!(target: LOG_TARGET, "compaction_context_started");
        let context_started = Instant::now();
        let context_service = self
            .run
            .service_snapshot::<ContextService>()
            .map_err(|error| {
                agent_telemetry::event!(Warn, "compaction_context_service_unavailable");
                tracing::warn!(target: LOG_TARGET, "compaction_context_service_unavailable");
                CompactError::Engine(format!("context service unavailable: {error}"))
            })?;
        let request = self
            .guarded(
                // 压缩请求携带本次使用的模型：上下文视图按它组装（不再传空模型）。
                context_service.api.get_request_context(
                    session_id,
                    None,
                    options.model.clone(),
                    QuerySource("compact".into()),
                    None,
                ),
                options.deadline,
                &options.cancellation,
            )
            .await?;
        agent_telemetry::event!(Info, "compaction_context_finished");
        tracing::info!(
            target: LOG_TARGET,
            duration_ms = context_started.elapsed().as_millis() as u64,
            ok = request.is_ok(),
            "compaction_context_finished",
        );
        check_request(options.deadline, &options.cancellation)?;
        let request = request.map_err(|error| {
            CompactError::Engine(format!("context view unavailable: {error:?}"))
        })?;
        let request = if options.direction.is_some() || options.message_id.is_some() {
            let view = self.session_messages(session_id).await?;
            let (start, end) = compaction_range(
                &view.messages,
                options.direction,
                options.message_id.as_ref(),
            )?;
            let selected = view.messages[start..=end].to_vec();
            let mut request = request;
            let renderer =
                crate::codeagent::context::request::attachment_renderer(&self.run, session_id);
            request.messages = adapter_messages(selected, &*renderer);
            request
        } else {
            request
        };

        agent_telemetry::event!(Info, "compaction_engine_started");
        tracing::info!(
            target: LOG_TARGET,
            message_count = request.messages.len(),
            "compaction_engine_started",
        );
        let engine_started = Instant::now();
        let summary = self
            .guarded(
                engine.compact(
                    session_id,
                    &request,
                    options.custom_instructions,
                    options.direction,
                    options.message_id,
                ),
                options.deadline,
                &options.cancellation,
            )
            .await?;
        agent_telemetry::event!(Info, "compaction_engine_finished");
        tracing::info!(
            target: LOG_TARGET,
            duration_ms = engine_started.elapsed().as_millis() as u64,
            ok = summary.is_ok(),
            "compaction_engine_finished",
        );
        check_request(options.deadline, &options.cancellation)?;
        let summary = summary?;

        if summary.text.trim().is_empty() {
            agent_telemetry::event!(Warn, "compaction_summary_empty");
            tracing::warn!(target: LOG_TARGET, "compaction_summary_empty");
            return Err(CompactError::ValidationFailed("empty summary".to_string()));
        }
        agent_telemetry::event!(Info, "compaction_summary_validated");
        tracing::info!(target: LOG_TARGET, "compaction_summary_validated");
        Ok(summary)
    }

    /// 等待 `future`，截止时间到达或取消信号触发时提前返回。
    /// 提前返回会丢弃 `future`，仍在进行的上下文查询与引擎工作随之停止。
    async fn guarded<F: Future>(
        &self,
        future: F,
        deadline: Instant,
        cancellation: &CancellationToken,
    ) -> Result<F::Output, CompactError> {
        check_request(deadline, cancellation)?;
        // 不使用 tokio::time：该接口不要求调用方启用时间驱动。独立线程在截止时间或请求结束时
        // 退出；请求结束由 guard 唤醒，避免提前完成/取消后线程继续睡到截止时间。
        let (deadline_tx, deadline_rx) = tokio::sync::oneshot::channel();
        let remaining = deadline.saturating_duration_since(Instant::now());
        let signal = Arc::new((Mutex::new(false), Condvar::new()));
        let thread_signal = Arc::clone(&signal);
        std::thread::Builder::new()
            .name("compaction-deadline".to_string())
            .spawn(move || {
                let (lock, wake) = &*thread_signal;
                let done = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                let (done, _) = wake
                    .wait_timeout_while(done, remaining, |done| !*done)
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                if !*done {
                    let _ = deadline_tx.send(());
                }
            })
            .map_err(|error| {
                CompactError::Engine(format!("deadline timer unavailable: {error}"))
            })?;
        let _notifier = DeadlineNotifier(signal);
        tokio::select! {
            output = future => Ok(output),
            _ = deadline_rx => {
                check_request(deadline, cancellation)?;
                Err(CompactError::DeadlineExceeded)
            }
            _ = cancellation.cancelled() => Err(CompactError::Aborted),
        }
    }
}

/// 请求结束时唤醒截止时间线程；Drop 在 future 完成、取消或提前返回时都会执行。
struct DeadlineNotifier(Arc<(Mutex<bool>, Condvar)>);

impl Drop for DeadlineNotifier {
    fn drop(&mut self) {
        let (lock, wake) = &*self.0;
        let mut done = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        *done = true;
        wake.notify_one();
    }
}

fn check_request(deadline: Instant, cancellation: &CancellationToken) -> Result<(), CompactError> {
    if cancellation.is_cancelled() {
        agent_telemetry::event!(Info, "compaction_cancelled");
        tracing::info!(target: LOG_TARGET, "compaction_cancelled");
        return Err(CompactError::Aborted);
    }
    if Instant::now() >= deadline {
        agent_telemetry::event!(Warn, "compaction_deadline_exceeded");
        tracing::warn!(target: LOG_TARGET, "compaction_deadline_exceeded");
        return Err(CompactError::DeadlineExceeded);
    }
    Ok(())
}

fn compaction_range(
    messages: &[Message],
    direction: Option<CompactDirection>,
    message_id: Option<&MessageId>,
) -> Result<(usize, usize), CompactError> {
    let Some(direction) = direction else {
        if message_id.is_some() {
            return Err(CompactError::ValidationFailed(
                "message_id requires a compact direction".to_owned(),
            ));
        }
        return Ok((0, messages.len() - 1));
    };
    let Some(message_id) = message_id else {
        return Err(CompactError::ValidationFailed(
            "compact direction requires a message_id".to_owned(),
        ));
    };
    let pivot = messages
        .iter()
        .position(|message| &message.head().id == message_id)
        .ok_or_else(|| CompactError::ValidationFailed("compact pivot not found".to_owned()))?;
    match direction {
        CompactDirection::UpTo => {
            if pivot == 0 {
                return Err(CompactError::NotEnoughMessages);
            }
            Ok((0, pivot - 1))
        }
        CompactDirection::From => Ok((pivot, messages.len() - 1)),
    }
}

/// 结果实际使用的操作标识：取边界消息标识 `compact-boundary-{操作标识}` 的后缀。
///
/// 边界消息由主流程的两个构造函数之一生成；结果不是这样构造时（如下游插件自己给出）退回
/// 边界消息的完整标识。
fn result_operation_id(result: &CompactionResult) -> String {
    result
        .boundary_marker
        .head()
        .id
        .0
        .strip_prefix("compact-boundary-")
        .unwrap_or(&result.boundary_marker.head().id.0)
        .to_owned()
}

pub(crate) fn boundary_message(operation_id: &str) -> Message {
    Message::CompactBoundary(BoundaryMessage {
        head: MessageHead {
            id: MessageId(format!("compact-boundary-{operation_id}")),
            uuid: Uuid::new_v4().to_string(),
            timestamp: chrono::Utc::now().to_rfc3339(),
            ..MessageHead::new()
        },
    })
}

pub(crate) fn summary_message(operation_id: &str, raw_summary: &str) -> Message {
    let mut body = ConversationMessage::new(vec![MessageBlock::Text {
        text: format_compact_summary(raw_summary),
    }]);
    body.synthesized = true;
    body.head = MessageHead {
        id: MessageId(format!("compact-summary-{operation_id}")),
        uuid: Uuid::new_v4().to_string(),
        timestamp: chrono::Utc::now().to_rfc3339(),
        meta: BTreeMap::from([("isCompactSummary".to_owned(), serde_json::Value::Bool(true))]),
        ..MessageHead::new()
    };
    Message::User(body)
}
/// 摘要消息正文：引擎返回纯摘要；仍防御性去掉可能残留的 `<analysis>` 草稿。
/// 摘要消息在会话里的固定前缀：落库时带上，线上（/message、SSE、v2 响应）统一去掉。
pub(crate) const COMPACT_SUMMARY_PREFIX: &str = "Compact summary\n";

/// 摘要消息标记：压缩把历史替换成一条带 `isCompactSummary` 的 user 消息。
fn is_compact_summary(message: &Message) -> bool {
    message
        .head()
        .meta
        .get("isCompactSummary")
        .and_then(serde_json::Value::as_bool)
        == Some(true)
}

/// 摘要消息里第一段文本正文；不是文本消息或没有正文时为空。
fn summary_message_text(result: &CompactionResult) -> Option<&str> {
    let message = result
        .summary_messages
        .iter()
        .find(|message| is_compact_summary(message))
        .or_else(|| result.summary_messages.first())?;
    message.blocks().iter().find_map(|block| match block {
        MessageBlock::Text { text } => Some(text.as_str()),
        _ => None,
    })
}

/// 将要写入转录的摘要消息正文（带固定前缀）。
///
/// 以结果里的摘要消息为准：`post/compact` 用替换后的结果时，正文跟着替换后的消息走；
/// 结果里没有可读的摘要消息正文时退回按纯摘要派生。
fn summary_body_of(result: &CompactionResult) -> String {
    summary_message_text(result)
        .map(str::to_owned)
        .unwrap_or_else(|| format_compact_summary(&result.raw_summary))
}

/// 线上摘要正文：落库正文去掉内部前缀后的 core 文本，与 `/message` 的正文逐字一致。
fn wire_summary_of(result: &CompactionResult) -> String {
    let body = summary_body_of(result);
    body.strip_prefix(COMPACT_SUMMARY_PREFIX)
        .unwrap_or(body.as_str())
        .to_owned()
}

fn format_compact_summary(raw: &str) -> String {
    let text = raw.trim();
    let text = match (text.find("<analysis>"), text.find("</analysis>")) {
        (Some(start), Some(end)) if end > start => {
            let after = &text[end + "</analysis>".len()..];
            after.trim()
        }
        _ => text,
    };
    let text = match (text.find("<summary>"), text.find("</summary>")) {
        (Some(start), Some(end)) if end > start => {
            let inner = &text[start + "<summary>".len()..end];
            inner.trim()
        }
        _ => text,
    };
    format!("Compact summary\n{text}")
}

fn map_session_error(error: SessionError) -> CompactError {
    match error {
        SessionError::NotFound => CompactError::SessionNotFound,
        error => CompactError::Engine(format!("session unavailable: {error:?}")),
    }
}

/// 压缩错误 → 对外失败：中止与失败分开，其余统一带上本次操作标识。
///
/// 分类标识与可诊断正文分开携带：传输层与自动压缩按 `kind` 判断类别，`error` 保留 `Debug`
/// 全文供排障，不再让两边各自对正文做子串匹配。
fn compaction_failure(error: CompactError, operation_id: OperationId) -> CompactionFailure {
    match error {
        CompactError::Aborted => CompactionFailure::Aborted { operation_id },
        error => CompactionFailure::Failed {
            kind: compact_error_kind(&error),
            error: format!("{error:?}"),
            operation_id,
        },
    }
}

fn map_replace_error(error: ReplaceMessageError) -> CompactError {
    match error {
        ReplaceMessageError::Write(MessageWriteError::StaleRevision { .. }) => {
            CompactError::RevisionConflict
        }
        ReplaceMessageError::InvalidRange(_) => {
            CompactError::ValidationFailed("invalid compact range".to_owned())
        }
        ReplaceMessageError::InvalidMessage(message) => CompactError::ValidationFailed(message),
        ReplaceMessageError::Write(error) => {
            CompactError::Engine(format!("session write failed: {error:?}"))
        }
    }
}

/// 提交阶段遇到修订冲突并重试：重试成功或最终失败时各记一条，未发生冲突时不记。
fn log_commit_retries(session_id: &SessionId, operation_id: &str, conflicts: u64) {
    if conflicts == 0 {
        return;
    }
    agent_telemetry::event!(Debug, "compaction_commit_retried", session_id = &session_id);
    tracing::debug!(
        target: LOG_TARGET,
        session_id = %session_id,
        operation_id,
        attempts = conflicts.saturating_add(1),
        kind = "revision_conflict",
        "compaction_commit_retried"
    );
}

/// 压缩策略指纹：内置压缩提示词文本的 SHA-256。
///
/// 预备插件生成摘要时记录该值，交付前的校验链把请求的提示词指纹与它比对，决定预备摘要
/// 是否仍然适用。
pub fn compaction_policy_fingerprint() -> PrefixFingerprint {
    PrefixFingerprint(crate::codeagent::compact_prepare::validate::hex(
        &Sha256::digest(full_compact_prompt(None).as_bytes()),
    ))
}

/// 压缩错误在日志里的种类：只取变体名，`Engine(String)` 的正文不进日志。
/// 压缩失败正文里「会话不存在」的稳定标识。
///
/// 自动压缩与传输层按它分类（不计入熔断、映射 404），不依赖 `Debug` 文案。
pub(crate) const SESSION_NOT_FOUND_KIND: &str = "session_not_found";

pub(crate) fn compact_error_kind(error: &CompactError) -> &'static str {
    match error {
        CompactError::Aborted => "aborted",
        CompactError::DeadlineExceeded => "deadline_exceeded",
        CompactError::NotEnoughMessages => "not_enough_messages",
        CompactError::PromptTooLong => "prompt_too_long",
        CompactError::Engine(_) => "engine",
        CompactError::EngineAlreadyRegistered => "engine_already_registered",
        CompactError::RevisionConflict => "revision_conflict",
        CompactError::CommitTicketMismatch => "commit_ticket_mismatch",
        CompactError::ValidationFailed(_) => "validation_failed",
        CompactError::SessionNotFound => SESSION_NOT_FOUND_KIND,
    }
}
