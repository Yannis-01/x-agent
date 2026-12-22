//! `session-revert` 的集成测试：回退编排（busy 短路、operation 分发、文件回退经 session-history、
//! 视图回退、token 补偿、两阶段标记、事件发布）、区间压缩（`summarize` / `summarize_up_to`）与
//! 轮内检查点（串行化、compact 门控、截断点解析、转发）。
//!
//! 业务用例直接以契约句柄装配 [`SessionRevert`]（会话用 `FakeSession`、session-history 用测试内
//! 假件、转录用真实 `Transcript` + 内存后端、运行时/compact/选模用假件），不依赖 Cordis 运行时；
//! 末尾的用例挂载真实插件，验证 Cordis 适配、服务发布、engine/compact 事件接线与 HTTP 端点。

use crate::support;

// 子代理范围的端口替身与业务单测共用一份（`tests/support/subagent_scope_ports.rs`）。
use crate::support::subagent_scope_ports as scope_ports;

use context_management_contracts::session::MessageExt;
use std::convert::Infallible;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use agent_runtime_contracts::TurnAdmissionScope;
use agent_runtime_contracts::execution_and_scheduling::{
    AbortReceipt, AgentError, AgentIdentity, AgentSnapshot, AgentState, AgentStatus, LoopStatus,
    RunAgentReceipt, RunAgentRequest, RuntimeLifecycle, ShutdownMode, SubmissionId,
    SubmissionReport, VisibilityStatus,
};
use agent_runtime_contracts::services::execution_and_scheduling::events::{
    EventEnvelope, LoopStageEvent,
};
use agent_runtime_contracts::services::execution_and_scheduling::{
    AgentRuntimeApi, AgentRuntimeService, LoopStage, LoopStageNotification,
};
use codeagent_plugin_session_management::ContextServiceSnapshot;
use codeagent_plugin_session_management::codeagent::event_envelope::envelope_for;
use codeagent_plugin_session_management::codeagent::session_revert::{
    RevertEventPort, SessionRevert,
};
use codeagent_plugin_session_management::plugin::codeagent::session_revert::SessionRevertPlugin;
use context_management_contracts::context::context_token_meter::NormalizedTokenUsage;
use context_management_contracts::session::SessionApi;
use context_management_contracts::session::file_backup::DiffStats;
use context_management_contracts::session::service::session_revert::SessionRevertedEvent;
use context_management_contracts::session::service::{
    SessionHistoryService, SessionRevertService, SessionService,
};
use context_management_contracts::session::session_history::{
    BackupService, EffectRange, EffectRollbackReport, HistoryError, ReversibleEffect,
    SessionHistoryApi,
};
use context_management_contracts::session::session_revert::{
    CheckpointRequest, MessageRemovedPayload, PendingRevert, RevertError, RevertOperation,
    RevertResult, SessionRevertApi, SessionRevertParams, SessionRevertedPayload,
};
use context_management_contracts::session::{Message, MessageId};
use context_management_contracts::session_management::compact::{
    CompactApi, CompactDirection, CompactEngine, CompactError, CompactRequest, CompactTrigger,
    CompactionCommitted, CompactionEndReason, CompactionEnded, CompactionFailure,
    CompactionStarted,
};
use context_management_contracts::session_management::service::compact::{
    CompactService, CompactionEndedEvent, CompactionStartedEvent,
};
use context_management_contracts::transcript::service::TranscriptService;
use context_management_contracts::{BoxFuture, SessionId, TurnId};
use cordis_plugin_sdk::{
    Listener, ListenerOptions, Plugin, PluginRunContext, PreparedPlugin, ResourceError, Service,
};
use core_contracts::{AgentId, ToolCallId};
use core_contracts::{ModelRef, ModelRole, ModelRouteScope};
use model_access_contracts::{ModelSelectionBackend, ModelSelectionError, SessionModelChoice};
use model_selection_contracts::services::ModelSelector;
use support::*;
use tool_execution_contracts::{
    ToolAuthority, ToolCall, ToolExecutionState, ToolFileEdit, ToolInvocationResult, ToolName,
    ToolOutcome, ToolResult,
};

// ---- 会话历史与事件口的假件 ----

/// 一次转发出去的检查点调用。
#[derive(Clone, Debug, PartialEq)]
struct RecordedCheckpoint {
    session_id: SessionId,
    message_id: MessageId,
    reason: String,
    label: Option<String>,
    cut_message_id: Option<MessageId>,
    step_id: Option<String>,
}

#[derive(Default)]
struct HistoryState {
    /// `revert_effects` 的调用参数（`from`, `to`）。
    revert_calls: Vec<(MessageId, Option<MessageId>)>,
    checkpoint_calls: Vec<RecordedCheckpoint>,
    /// `enter:<id>` / `exit:<id>` 事件序列：串行化断言用。
    sequence: Vec<String>,
    /// 每次 `revert_effects` 的目标会话，按调用顺序。
    reverted_sessions: Vec<SessionId>,
    report: EffectRollbackReport,
    revert_error: Option<HistoryError>,
    checkpoint_error: Option<HistoryError>,
}

/// 记录调用并可在调用中间让出执行权的 session-history 假件。
#[derive(Clone, Default)]
struct FakeHistory {
    state: Arc<Mutex<HistoryState>>,
}

impl FakeHistory {
    fn with_report(report: EffectRollbackReport) -> Self {
        let history = Self::default();
        history.locked().report = report;
        history
    }

    fn with_revert_error(error: HistoryError) -> Self {
        let history = Self::default();
        history.locked().revert_error = Some(error);
        history
    }

    fn with_checkpoint_error(error: HistoryError) -> Self {
        let history = Self::default();
        history.locked().checkpoint_error = Some(error);
        history
    }

    fn locked(&self) -> std::sync::MutexGuard<'_, HistoryState> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn revert_calls(&self) -> Vec<(MessageId, Option<MessageId>)> {
        self.locked().revert_calls.clone()
    }

    fn reverted_sessions(&self) -> Vec<SessionId> {
        self.locked().reverted_sessions.clone()
    }

    fn checkpoint_calls(&self) -> Vec<RecordedCheckpoint> {
        self.locked().checkpoint_calls.clone()
    }

    fn sequence(&self) -> Vec<String> {
        self.locked().sequence.clone()
    }

    fn push_sequence(&self, line: impl Into<String>) {
        self.locked().sequence.push(line.into());
    }
}

impl SessionHistoryApi for FakeHistory {
    fn record_effect<'a>(
        &'a self,
        _session_id: &'a SessionId,
        _message_id: MessageId,
        _effect: ReversibleEffect,
    ) -> BoxFuture<'a, Result<(), HistoryError>> {
        Box::pin(async { Ok(()) })
    }

    fn register_backup_service(
        &self,
        _service: Box<dyn BackupService>,
    ) -> Result<(), HistoryError> {
        Ok(())
    }

    fn get_effects(
        &self,
        _session_id: &SessionId,
        _range: EffectRange,
    ) -> Result<Vec<ReversibleEffect>, HistoryError> {
        Ok(Vec::new())
    }

    fn revert_effects<'a>(
        &'a self,
        session_id: &'a SessionId,
        from: MessageId,
        to: Option<MessageId>,
    ) -> BoxFuture<'a, Result<EffectRollbackReport, HistoryError>> {
        self.push_sequence(format!("enter:{}", from.0));
        let session = session_id.clone();
        let history = self.clone();
        let call = (from.clone(), to);
        Box::pin(async move {
            let (report, error) = {
                let mut state = history.locked();
                state.reverted_sessions.push(session);
                state.revert_calls.push(call);
                (state.report.clone(), state.revert_error.clone())
            };
            // 让出一次执行权：若没有 per-session 串行，两次回退会在这里交错。
            yield_once().await;
            history.push_sequence(format!("exit:{}", from.0));
            match error {
                Some(error) => Err(error),
                None => Ok(report),
            }
        })
    }

    fn record_checkpoint<'a>(
        &'a self,
        session_id: &'a SessionId,
        message_id: MessageId,
        reason: &'a str,
        label: Option<&'a str>,
        cut_message_id: Option<MessageId>,
        step_id: Option<&'a str>,
    ) -> BoxFuture<'a, Result<(), HistoryError>> {
        self.push_sequence(format!("enter:{}", message_id.0));
        let history = self.clone();
        let call = RecordedCheckpoint {
            session_id: session_id.clone(),
            message_id: message_id.clone(),
            reason: reason.to_string(),
            label: label.map(str::to_string),
            cut_message_id,
            step_id: step_id.map(str::to_string),
        };
        Box::pin(async move {
            let error = {
                let mut state = history.locked();
                state.checkpoint_calls.push(call);
                state.checkpoint_error.clone()
            };
            // 让出一次执行权：若检查点没有串行化，两次转发会在这里交错。
            yield_once().await;
            history.push_sequence(format!("exit:{}", message_id.0));
            match error {
                Some(error) => Err(error),
                None => Ok(()),
            }
        })
    }
}

/// 让出一次执行权、不依赖 tokio 运行时的 `yield_now`。
async fn yield_once() {
    let mut yielded = false;
    futures_util::future::poll_fn(move |cx| {
        if yielded {
            std::task::Poll::Ready(())
        } else {
            yielded = true;
            cx.waker().wake_by_ref();
            std::task::Poll::Pending
        }
    })
    .await;
}

/// 记录型事件出口。
#[derive(Default)]
struct RecordingEvents {
    emitted: Mutex<Vec<Emitted>>,
}

#[derive(Clone, Debug)]
enum Emitted {
    /// 外层会话标识在前，业务属性在后。
    Reverted(SessionId, SessionRevertedPayload),
}

impl RecordingEvents {
    fn emitted(&self) -> Vec<Emitted> {
        self.emitted
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }
}

impl RevertEventPort for RecordingEvents {
    fn message_removed<'a>(
        &'a self,
        _session_id: &'a SessionId,
        _payload: MessageRemovedPayload,
    ) -> BoxFuture<'a, ()> {
        // message/removed 由会话视图回退路径发布；本插件不再重复发布。
        Box::pin(async {})
    }

    fn session_reverted<'a>(
        &'a self,
        session_id: &'a SessionId,
        payload: SessionRevertedPayload,
    ) -> BoxFuture<'a, ()> {
        self.emitted
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push(Emitted::Reverted(session_id.clone(), payload));
        Box::pin(async {})
    }
}

// ---- 运行时 / compact / 选模的假件 ----

/// 运行时状态假件：按会话返回固定可见状态，其余接口不参与回退。
#[derive(Clone)]
struct FakeRuntime {
    status: VisibilityStatus,
}

impl FakeRuntime {
    fn snapshot(&self, session_id: &SessionId) -> AgentSnapshot {
        AgentSnapshot {
            identity: AgentIdentity {
                runtime_id: "runtime-test".into(),
                session_id: session_id.clone(),
                agent_instance_id: "instance-test".into(),
                ..AgentIdentity::default()
            },
            agent_state: AgentState {
                status: self.status,
                loop_status: LoopStatus::Idle,
                agent_status: AgentStatus::Idle,
            },
            // 与旧快照的缺省语义一致：没有交互信息时按交互式受理。
            interactive: true,
        }
    }
}

impl AgentRuntimeApi for FakeRuntime {
    fn run_agent<'a>(
        &'a self,
        _request: RunAgentRequest,
    ) -> BoxFuture<'a, Result<RunAgentReceipt, AgentError>> {
        Box::pin(async { Err(AgentError::InvalidInput) })
    }

    fn wait_submission<'a>(
        &'a self,
        _session_id: &'a SessionId,
        _submission_id: &'a SubmissionId,
    ) -> BoxFuture<'a, Result<SubmissionReport, AgentError>> {
        Box::pin(async { Err(AgentError::InvalidInput) })
    }

    fn status(&self, session_id: &SessionId) -> Result<AgentSnapshot, AgentError> {
        Ok(self.snapshot(session_id))
    }

    fn list(&self) -> Result<Vec<AgentSnapshot>, AgentError> {
        Ok(Vec::new())
    }

    fn abort<'a>(
        &'a self,
        _session_id: &'a SessionId,
    ) -> BoxFuture<'a, Result<AbortReceipt, AgentError>> {
        Box::pin(async { Err(AgentError::InvalidInput) })
    }

    fn dispose<'a>(&'a self, _session_id: &'a SessionId) -> BoxFuture<'a, Result<(), AgentError>> {
        Box::pin(async { Ok(()) })
    }

    fn shutdown<'a>(&'a self, _mode: ShutdownMode) -> BoxFuture<'a, Result<(), AgentError>> {
        Box::pin(async { Ok(()) })
    }

    fn lifecycle(&self) -> RuntimeLifecycle {
        RuntimeLifecycle::Open
    }
}

/// 一次压缩请求的可断言参数。
#[derive(Clone, Debug)]
struct RecordedCompact {
    session_id: SessionId,
    operation_id: String,
    trigger: CompactTrigger,
    direction: Option<CompactDirection>,
    message_id: Option<MessageId>,
    custom_instructions: Option<String>,
    model: ModelRef,
    deadline: Instant,
}

#[derive(Default)]
struct CompactState {
    requests: Vec<RecordedCompact>,
    failure: Option<CompactionFailure>,
}

/// compact 假件：记录请求并返回固定提交结果。
#[derive(Clone, Default)]
struct FakeCompact {
    state: Arc<Mutex<CompactState>>,
}

impl FakeCompact {
    fn with_failure(failure: CompactionFailure) -> Self {
        let compact = Self::default();
        compact.locked().failure = Some(failure);
        compact
    }

    fn locked(&self) -> std::sync::MutexGuard<'_, CompactState> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn requests(&self) -> Vec<RecordedCompact> {
        self.locked().requests.clone()
    }
}

impl CompactApi for FakeCompact {
    fn request_compaction<'a>(
        &'a self,
        session_id: &'a SessionId,
        request: CompactRequest,
    ) -> BoxFuture<'a, Result<CompactionCommitted, CompactionFailure>> {
        let compact = self.clone();
        let session_id = session_id.clone();
        Box::pin(async move {
            let failure = {
                let mut state = compact.locked();
                state.requests.push(RecordedCompact {
                    session_id: session_id.clone(),
                    operation_id: request.operation_id.clone(),
                    trigger: request.trigger,
                    direction: request.direction,
                    message_id: request.message_id.clone(),
                    custom_instructions: request.custom_instructions.clone(),
                    model: request.model.clone(),
                    deadline: request.deadline,
                });
                state.failure.clone()
            };
            match failure {
                Some(failure) => Err(failure),
                None => Ok(CompactionCommitted {
                    trigger: request.trigger,
                    revision: context_management_contracts::session::MessageRevision {
                        revision_id: "2".to_owned(),
                    },
                    operation_id: request.operation_id,
                    summary_text: "summary text".to_owned(),
                    // 回退用例不关心压缩统计，这里给最小值。
                    pre_tokens: 0_u64,
                    messages_summarized: 0_u32,
                    preserved_segment: false,
                    autocontinue: true,
                }),
            }
        })
    }

    fn generate_summary<'a>(
        &'a self,
        _session_id: &'a SessionId,
        _request: CompactRequest,
    ) -> BoxFuture<
        'a,
        Result<
            context_management_contracts::session_management::compact::CompactSummary,
            CompactError,
        >,
    > {
        Box::pin(async { Err(CompactError::Engine("not used by revert".to_owned())) })
    }

    fn register_engine(&self, _engine: Box<dyn CompactEngine>) -> Result<(), CompactError> {
        Ok(())
    }
}

/// 选模假件：`current` 返回固定模型。
struct FakeSelection {
    model: ModelRef,
}

impl ModelSelectionBackend for FakeSelection {
    fn current(
        &self,
        _session_id: &str,
        _scope: TurnAdmissionScope<'_>,
    ) -> Result<SessionModelChoice, ModelSelectionError> {
        Ok(SessionModelChoice {
            model: self.model.clone(),
            stored: None,
            revision: None,
        })
    }

    fn select_for_session(
        &self,
        _session_id: &str,
        _scope: TurnAdmissionScope<'_>,
        _model: &ModelRef,
    ) -> Result<(), ModelSelectionError> {
        Ok(())
    }

    fn restore_default(
        &self,
        _session_id: &str,
        _scope: TurnAdmissionScope<'_>,
    ) -> Result<ModelRef, ModelSelectionError> {
        Ok(self.model.clone())
    }

    fn resolve_role(
        &self,
        _role: ModelRole,
        _session_id: Option<&str>,
        _scope: Option<TurnAdmissionScope<'_>>,
    ) -> Result<ModelRef, ModelSelectionError> {
        Ok(self.model.clone())
    }

    fn default_preference(
        &self,
        _scope: TurnAdmissionScope<'_>,
    ) -> Result<Option<ModelRef>, ModelSelectionError> {
        Ok(Some(self.model.clone()))
    }

    fn set_default(
        &self,
        _scope: TurnAdmissionScope<'_>,
        _model: Option<&ModelRef>,
    ) -> Result<(), ModelSelectionError> {
        Ok(())
    }

    fn initial_model(
        &self,
        _scope: TurnAdmissionScope<'_>,
    ) -> Result<ModelRef, ModelSelectionError> {
        Ok(self.model.clone())
    }

    fn initial_model_for(
        &self,
        _scope: TurnAdmissionScope<'_>,
        _routes: &ModelRouteScope,
    ) -> Result<ModelRef, ModelSelectionError> {
        Ok(self.model.clone())
    }
}

// ---- 夹具 ----

/// 回退业务夹具：`FakeSession` + 记录的 session-history + 记录的事件口 + 内存转录后端。
struct Harness {
    session: Arc<FakeSession>,
    history: FakeHistory,
    events: Arc<RecordingEvents>,
    backend: InMemoryBackend,
    revert: SessionRevert,
}

fn harness() -> Harness {
    harness_with(FakeHistory::default())
}

fn harness_with(history: FakeHistory) -> Harness {
    build(history, None, None, None)
}

/// 组装夹具：`runtime_status` / `compact` / `model` 为 `None` 时对应可选依赖缺席。
fn build(
    history: FakeHistory,
    runtime_status: Option<VisibilityStatus>,
    compact: Option<FakeCompact>,
    model: Option<ModelRef>,
) -> Harness {
    let session = Arc::new(FakeSession::new());
    let session_service = Arc::new(SessionService {
        api: Box::new((*session).clone()),
    });
    let history_service = Arc::new(SessionHistoryService {
        api: Box::new(history.clone()),
    });
    let events = Arc::new(RecordingEvents::default());
    let backend = InMemoryBackend::new();
    let transcript = transcript_service(&backend);
    let mut revert =
        SessionRevert::new(session_service, history_service, events.clone(), transcript);
    if let Some(status) = runtime_status {
        revert = revert.with_agent_runtime(Arc::new(AgentRuntimeService {
            api: Box::new(FakeRuntime { status }),
        }));
    }
    if let Some(compact) = compact {
        revert = revert.with_compact(Arc::new(CompactService {
            api: Box::new(compact),
        }));
    }
    if let Some(model) = model {
        revert = revert.with_model_selector(Arc::new(ModelSelector::new(FakeSelection { model })));
    }
    Harness {
        session,
        history,
        events,
        backend,
        revert,
    }
}

impl Harness {
    fn sid(&self) -> SessionId {
        SessionId::from("s")
    }

    /// 登记会话、布置消息视图，并登记转录后端（token 补偿要写入需要它）。
    fn seed(&self, messages: Vec<Message>) {
        self.session.register(&self.sid());
        self.session.set_messages(messages);
        self.backend.seed(&self.sid(), Vec::new());
    }

    fn params(&self, message_id: &str, operation: Option<RevertOperation>) -> SessionRevertParams {
        SessionRevertParams {
            session_id: self.sid(),
            message_id: MessageId(message_id.into()),
            part_id: None,
            operation,
            feedback: None,
        }
    }

    fn revert(
        &self,
        message_id: &str,
        operation: Option<RevertOperation>,
    ) -> Result<RevertResult, RevertError> {
        futures_executor::block_on(
            self.revert
                .revert_session(self.params(message_id, operation)),
        )
    }

    fn view_ids(&self) -> Vec<String> {
        self.session
            .messages_snapshot()
            .into_iter()
            .map(|message| message.head().id.0.clone())
            .collect()
    }

    /// 转录里 `session-tokens-accumulated` 条目的累计值，按写入顺序。
    fn accumulated_tokens_entries(&self) -> Vec<u64> {
        self.backend
            .entries(&self.sid())
            .into_iter()
            .filter(|entry| entry["type"] == "session-tokens-accumulated")
            .filter_map(|entry| entry["accumulatedTokens"].as_u64())
            .collect()
    }
}

fn user(id: &str) -> Message {
    let mut message = user_message(id, "");
    message.head_mut().uuid = format!("uuid-{id}");
    message
}

fn assistant(id: &str) -> Message {
    let mut message = assistant_message(id, "");
    message.head_mut().uuid = format!("uuid-{id}");
    message
}

/// 带用量的 assistant 消息：token 补偿的累计值由此计算。
fn assistant_with_usage(
    id: &str,
    input_tokens: u64,
    output_tokens: u64,
    cache_creation: u64,
    cache_read: u64,
) -> Message {
    let mut message = assistant(id);
    message.conversation_mut().unwrap().usage = Some(NormalizedTokenUsage {
        input_tokens,
        output_tokens,
        cache_creation_input_tokens: cache_creation,
        cache_read_input_tokens: cache_read,
    });
    message
}

/// 只含空片段的 tool 消息：用于验证截断点回溯跳过非对话角色。
fn tool(id: &str) -> Message {
    let mut message = message(id, Message::Tool, Vec::new());
    message.head_mut().uuid = format!("uuid-{id}");
    message
}

fn ids(values: &[&str]) -> Vec<MessageId> {
    values.iter().map(|id| MessageId((*id).into())).collect()
}

/// 把 RFC3339 文本解析成时刻，用来布置「锚点之前/之后派发」的子代理记录。
fn instant(text: &str) -> chrono::DateTime<chrono::Utc> {
    chrono::DateTime::parse_from_rfc3339(text)
        .expect("the test literals are RFC3339")
        .with_timezone(&chrono::Utc)
}

/// 夹具变体：额外装配子代理端口（判定「锚点之后派发的子会话」）。
fn harness_with_subagent_scope(subagent: &Arc<scope_ports::FakeSubagent>) -> Harness {
    let mut harness = harness();
    harness.revert = harness
        .revert
        .clone()
        .with_subagent_scope(scope_ports::coordination(subagent));
    harness
}

// ---- 回退编排 ----

#[test]
fn both_rolls_back_files_then_truncates_the_view() {
    let report = EffectRollbackReport {
        rolled_back: 2,
        skipped: 0,
        checkpoint_reason: Some("stop".into()),
        checkpoint_step_id: None,
        diff_stats: Some(DiffStats {
            files_changed: vec!["a.txt".into(), "b.txt".into()],
            insertions: 5,
            deletions: 2,
        }),
    };
    let h = harness_with(FakeHistory::with_report(report));
    h.seed(vec![user("m1"), assistant("m2"), user("m3")]);

    let result = h
        .revert("m2", Some(RevertOperation::Both))
        .expect("both revert succeeds");

    // 文件恢复经 session-history 编排，range 为 anchor..最新。
    assert_eq!(
        h.history.revert_calls(),
        vec![(MessageId("m2".into()), None)]
    );
    // 视图截断到 anchor 之前。
    assert_eq!(h.view_ids(), vec!["m1"]);
    // 结果：removed ids、diff 汇总、回退后的会话响应。
    assert_eq!(result.revert.message_id, MessageId("m2".into()));
    assert_eq!(result.revert.operation, RevertOperation::Both);
    assert_eq!(result.revert.removed_message_ids, ids(&["m2", "m3"]));
    let diff = result.revert.diff.expect("diff 来自回退报告");
    assert_eq!(
        diff.files_changed,
        vec![
            std::path::PathBuf::from("a.txt"),
            std::path::PathBuf::from("b.txt")
        ]
    );
    assert_eq!((diff.insertions, diff.deletions), (5, 2));
    assert_eq!(result.session.info.id, h.sid());
    assert_eq!(result.session.message_count, Some(1));

    // 两阶段标记：rewind 成功后写入。
    let pending: PendingRevert = h.revert.pending_revert(&h.sid()).expect("pending marker");
    assert_eq!(pending.message_id, MessageId("m2".into()));
    assert_eq!(pending.part_id, None);

    // 事件：本插件发布 session/reverted；message/removed 由会话视图回退路径逐条发布，不在这里重复。
    let emitted = h.events.emitted();
    assert_eq!(emitted.len(), 1, "只发一条回退完成通知");
    match &emitted[0] {
        Emitted::Reverted(session_id, payload) => {
            assert_eq!(session_id, &h.sid());
            assert_eq!(payload.message_id, MessageId("m2".into()));
            assert_eq!(payload.part_id, None);
            assert!(payload.snapshot.is_none());
        }
    }
}

#[test]
fn forget_session_clears_pending_revert_marker_and_lock_slot() {
    let h = harness();
    h.seed(vec![user("m1"), assistant("m2")]);
    h.revert("m2", Some(RevertOperation::Both))
        .expect("both revert succeeds");
    assert!(h.revert.pending_revert(&h.sid()).is_some());

    h.revert.forget_session(&h.sid());

    assert!(
        h.revert.pending_revert(&h.sid()).is_none(),
        "关闭或删除后 pending 标记与锁槽位一并释放"
    );
}

#[test]
fn conversation_skips_file_rollback_but_truncates_and_emits() {
    let h = harness();
    h.seed(vec![user("m1"), assistant("m2")]);

    let result = h
        .revert("m2", Some(RevertOperation::Conversation))
        .expect("conversation revert succeeds");

    assert!(
        h.history.revert_calls().is_empty(),
        "conversation 不调 revert_effects"
    );
    assert_eq!(h.view_ids(), vec!["m1"]);
    assert_eq!(result.revert.removed_message_ids, ids(&["m2"]));
    assert!(result.revert.diff.is_none());
    assert_eq!(h.events.emitted().len(), 1, "只发一条回退完成通知");
    assert!(h.revert.pending_revert(&h.sid()).is_some());
}

#[test]
fn a_both_revert_also_rolls_back_the_subagent_file_effects() {
    let subagent = Arc::new(scope_ports::FakeSubagent::new());
    let h = harness_with_subagent_scope(&subagent);
    let mut before = user("m1");
    before.head_mut().timestamp = "2026-12-14T09:00:00Z".to_owned();
    let mut anchor = assistant("m2");
    anchor.head_mut().timestamp = "2026-12-14T10:00:00Z".to_owned();
    h.seed(vec![before, anchor]);
    let child = SessionId::from("child-1");
    h.session.register(&child);
    subagent.with_task(&h.sid(), "child-1", instant("2026-12-14T10:30:00Z"));
    subagent.with_task(&h.sid(), "child-0", instant("2026-12-14T08:00:00Z"));

    h.revert("m2", Some(RevertOperation::Both))
        .expect("both revert succeeds");

    // 父会话先回退，紧随其后是锚点之后派发的子会话；更早派发的 child-0 不在范围内。
    assert_eq!(
        h.history.reverted_sessions(),
        vec![h.sid(), child],
        "父会话与锚点之后的子会话都要回退文件变更"
    );
}

#[test]
fn a_both_revert_skips_subagent_effects_dispatched_before_the_anchor() {
    let subagent = Arc::new(scope_ports::FakeSubagent::new());
    let h = harness_with_subagent_scope(&subagent);
    let mut before = user("m1");
    before.head_mut().timestamp = "2026-12-14T09:00:00Z".to_owned();
    let mut anchor = assistant("m2");
    anchor.head_mut().timestamp = "2026-12-14T10:00:00Z".to_owned();
    h.seed(vec![before, anchor]);
    subagent.with_task(&h.sid(), "child-0", instant("2026-12-14T08:00:00Z"));

    h.revert("m2", Some(RevertOperation::Both))
        .expect("both revert succeeds");

    assert_eq!(
        h.history.reverted_sessions(),
        vec![h.sid()],
        "锚点之前派发的子代理不受这次回退影响"
    );
}

#[test]
fn a_conversation_revert_does_not_touch_subagent_file_effects() {
    let subagent = Arc::new(scope_ports::FakeSubagent::new());
    let h = harness_with_subagent_scope(&subagent);
    let mut before = user("m1");
    before.head_mut().timestamp = "2026-12-14T09:00:00Z".to_owned();
    let mut anchor = assistant("m2");
    anchor.head_mut().timestamp = "2026-12-14T10:00:00Z".to_owned();
    h.seed(vec![before, anchor]);
    subagent.with_task(&h.sid(), "child-1", instant("2026-12-14T10:30:00Z"));

    h.revert("m2", Some(RevertOperation::Conversation))
        .expect("conversation revert succeeds");

    assert!(
        h.history.reverted_sessions().is_empty(),
        "只回退会话时不动文件，也不碰子会话"
    );
}

#[test]
fn code_rolls_back_files_only() {
    let h = harness();
    h.seed(vec![user("m1"), assistant("m2")]);

    let result = h
        .revert("m2", Some(RevertOperation::Code))
        .expect("code revert succeeds");

    assert_eq!(
        h.history.revert_calls(),
        vec![(MessageId("m2".into()), None)]
    );
    assert_eq!(
        h.view_ids(),
        vec!["m1", "m2"],
        "code 只回文件，会话视图不动"
    );
    assert_eq!(result.revert.operation, RevertOperation::Code);
    assert!(
        result.revert.removed_message_ids.is_empty(),
        "code 不报告被移除消息"
    );
    assert!(
        h.revert.pending_revert(&h.sid()).is_none(),
        "code 不写两阶段回退标记"
    );
    assert!(
        h.accumulated_tokens_entries().is_empty(),
        "code 不写 token 补偿"
    );
}

#[test]
fn missing_anchor_is_not_found_without_side_effects() {
    let h = harness();
    h.seed(vec![user("m1")]);
    let revision_before = h.session.revision();

    let error = h
        .revert("missing", Some(RevertOperation::Both))
        .expect_err("anchor 不存在");

    assert!(matches!(error, RevertError::NotFound(_)), "实际 {error:?}");
    assert!(h.history.revert_calls().is_empty());
    assert_eq!(h.view_ids(), vec!["m1"]);
    assert_eq!(h.session.revision(), revision_before, "不得执行视图回退");
    assert!(h.events.emitted().is_empty());
    assert!(h.revert.pending_revert(&h.sid()).is_none());
    assert!(
        h.backend.append_calls().is_empty(),
        "NotFound 不写 token 补偿"
    );
}

#[test]
fn file_rollback_failure_does_not_abort_the_revert() {
    let h = harness_with(FakeHistory::with_revert_error(HistoryError::Io(
        "disk unavailable".into(),
    )));
    h.seed(vec![user("m1"), assistant("m2")]);

    let result = h
        .revert("m2", Some(RevertOperation::Both))
        .expect("文件回退失败只降级");

    assert_eq!(h.history.revert_calls().len(), 1);
    assert!(result.revert.diff.is_none(), "失败时没有 diff 汇总");
    assert_eq!(h.view_ids(), vec!["m1"], "视图回退照常执行");
    assert_eq!(h.events.emitted().len(), 1, "只发一条回退完成通知");
}

#[test]
fn unregistered_session_is_reported_as_not_found() {
    let h = harness();
    let error = h
        .revert("m1", Some(RevertOperation::Both))
        .expect_err("会话不存在");
    assert!(matches!(error, RevertError::NotFound(_)), "实际 {error:?}");
}

#[test]
fn concurrent_reverts_on_one_session_do_not_interleave() {
    let h = harness();
    h.seed(vec![user("m1"), assistant("m2"), user("m3")]);

    let first = h
        .revert
        .revert_session(h.params("m2", Some(RevertOperation::Both)));
    let second = h
        .revert
        .revert_session(h.params("m1", Some(RevertOperation::Both)));
    let (first, second) = futures_executor::block_on(futures_util::future::join(first, second));

    // 文件回退严格排队：前一次 exit 之后才开始下一次。
    assert_eq!(
        h.history.sequence(),
        vec!["enter:m2", "exit:m2", "enter:m1", "exit:m1"]
    );
    let first = first.expect("第一次回退成功");
    let second = second.expect("第二次回退成功");
    // 后一次看到的是前一次截断后的视图，因此只移除 m1。
    assert_eq!(first.revert.removed_message_ids, ids(&["m2", "m3"]));
    assert_eq!(second.revert.removed_message_ids, ids(&["m1"]));
    assert!(h.view_ids().is_empty());
}

// ---- busy 短路 ----

#[test]
fn busy_session_skips_all_orchestration() {
    let h = build(
        FakeHistory::default(),
        Some(VisibilityStatus::Busy),
        None,
        None,
    );
    h.seed(vec![user("m1"), assistant("m2")]);
    let revision_before = h.session.revision();

    let result = h
        .revert("m2", Some(RevertOperation::Both))
        .expect("busy 短路仍返回原会话");

    assert!(
        result.revert.removed_message_ids.is_empty(),
        "busy 不删除消息"
    );
    assert!(result.revert.diff.is_none(), "busy 没有 diff");
    assert_eq!(result.revert.operation, RevertOperation::Both);
    assert_eq!(result.revert.message_id, MessageId("m2".into()));
    assert_eq!(result.session.info.id, h.sid());
    // 无副作用：文件回退、视图回退、事件、标记与 token 补偿都没有发生。
    assert!(h.history.revert_calls().is_empty());
    assert_eq!(h.view_ids(), vec!["m1", "m2"]);
    assert_eq!(h.session.revision(), revision_before);
    assert!(h.events.emitted().is_empty());
    assert!(h.revert.pending_revert(&h.sid()).is_none());
    assert!(h.backend.append_calls().is_empty());
}

#[test]
fn requires_action_session_also_skips_all_orchestration() {
    let h = build(
        FakeHistory::default(),
        Some(VisibilityStatus::RequiresAction),
        None,
        None,
    );
    h.seed(vec![user("m1"), assistant("m2")]);

    let result = h
        .revert("m2", Some(RevertOperation::Both))
        .expect("requires_action 短路");

    assert!(result.revert.removed_message_ids.is_empty());
    assert_eq!(h.view_ids(), vec!["m1", "m2"]);
    assert!(h.history.revert_calls().is_empty());
}

#[test]
fn busy_short_circuit_also_covers_summarize() {
    let compact = FakeCompact::default();
    let h = build(
        FakeHistory::default(),
        Some(VisibilityStatus::Busy),
        Some(compact.clone()),
        Some(model_ref("model-x")),
    );
    h.seed(vec![user("m1"), assistant("m2")]);

    let result = h
        .revert("m2", Some(RevertOperation::Summarize))
        .expect("busy 短路先于 summarize");

    assert!(result.revert.removed_message_ids.is_empty());
    assert!(compact.requests().is_empty(), "busy 时不发起压缩请求");
}

#[test]
fn idle_session_reverts_normally() {
    let h = build(
        FakeHistory::default(),
        Some(VisibilityStatus::Idle),
        None,
        None,
    );
    h.seed(vec![user("m1"), assistant("m2")]);

    let result = h
        .revert("m2", Some(RevertOperation::Both))
        .expect("idle 会话正常回退");

    assert_eq!(result.revert.removed_message_ids, ids(&["m2"]));
    assert_eq!(h.view_ids(), vec!["m1"]);
    assert_eq!(
        h.history.revert_calls(),
        vec![(MessageId("m2".into()), None)]
    );
}

// ---- summarize / summarize_up_to ----

#[test]
fn summarize_requests_a_from_direction_compaction() {
    let compact = FakeCompact::default();
    let model = model_ref("model-x");
    let h = build(
        FakeHistory::default(),
        None,
        Some(compact.clone()),
        Some(model.clone()),
    );
    h.seed(vec![user("m1"), assistant("m2")]);

    let started = Instant::now();
    let result = h
        .revert("m2", Some(RevertOperation::Summarize))
        .expect("summarize 成功");

    let requests = compact.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].session_id, h.sid());
    assert_eq!(requests[0].direction, Some(CompactDirection::From));
    assert_eq!(requests[0].message_id, Some(MessageId("m2".into())));
    assert_eq!(requests[0].trigger, CompactTrigger::Manual);
    assert!(requests[0].custom_instructions.is_none());
    assert_eq!(requests[0].model, model);
    assert!(
        !requests[0].operation_id.is_empty(),
        "operation id 由调用方生成"
    );
    let deadline = requests[0].deadline.duration_since(started);
    assert!(
        deadline >= Duration::from_secs(299) && deadline <= Duration::from_secs(301),
        "截止时间为 now+300s，实际 {deadline:?}"
    );
    // 压缩不执行文件回退与边界写入。
    assert!(h.history.revert_calls().is_empty());
    assert_eq!(h.view_ids(), vec!["m1", "m2"]);
    assert!(h.events.emitted().is_empty());
    assert!(h.revert.pending_revert(&h.sid()).is_none());
    // 结果：operation 原值、diff 为空、移除列表为空。
    assert_eq!(result.revert.operation, RevertOperation::Summarize);
    assert_eq!(result.revert.message_id, MessageId("m2".into()));
    assert!(result.revert.diff.is_none());
    assert!(result.revert.removed_message_ids.is_empty());
    assert_eq!(result.session.info.id, h.sid());
}

#[test]
fn summarize_passes_feedback_as_custom_instructions() {
    let compact = FakeCompact::default();
    let h = build(
        FakeHistory::default(),
        None,
        Some(compact.clone()),
        Some(model_ref("model-x")),
    );
    h.seed(vec![user("m1"), assistant("m2")]);

    let result = futures_executor::block_on(h.revert.revert_session(SessionRevertParams {
        session_id: h.sid(),
        message_id: MessageId("m2".into()),
        part_id: None,
        operation: Some(RevertOperation::Summarize),
        feedback: Some("focus on auth".to_owned()),
    }));
    result.expect("summarize with feedback succeeds");

    let requests = compact.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(
        requests[0].custom_instructions.as_deref(),
        Some("focus on auth")
    );
}

#[test]
fn summarize_up_to_requests_an_up_to_direction_compaction() {
    let compact = FakeCompact::default();
    let h = build(
        FakeHistory::default(),
        None,
        Some(compact.clone()),
        Some(model_ref("model-x")),
    );
    h.seed(vec![user("m1"), assistant("m2"), user("m3")]);

    let result = h
        .revert("m2", Some(RevertOperation::SummarizeUpTo))
        .expect("summarize_up_to 成功");

    let requests = compact.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].direction, Some(CompactDirection::UpTo));
    assert_eq!(requests[0].message_id, Some(MessageId("m2".into())));
    assert_eq!(result.revert.operation, RevertOperation::SummarizeUpTo);
    assert_eq!(h.view_ids(), vec!["m1", "m2", "m3"], "压缩不截断视图");
}

#[test]
fn summarize_without_model_selector_reports_internal_error() {
    let compact = FakeCompact::default();
    let h = build(FakeHistory::default(), None, Some(compact.clone()), None);
    h.seed(vec![user("m1"), assistant("m2")]);

    let error = h
        .revert("m2", Some(RevertOperation::Summarize))
        .expect_err("选模服务缺席");

    assert!(
        matches!(&error, RevertError::Internal(message) if message.contains("model selector unavailable")),
        "实际 {error:?}"
    );
    assert!(compact.requests().is_empty(), "缺选模时不发起压缩");
}

#[test]
fn summarize_compaction_failure_is_reported() {
    let compact = FakeCompact::with_failure(CompactionFailure::Failed {
        kind: "engine",
        error: "engine exploded".to_owned(),
        operation_id: "op-1".to_owned(),
    });
    let h = build(
        FakeHistory::default(),
        None,
        Some(compact),
        Some(model_ref("model-x")),
    );
    h.seed(vec![user("m1"), assistant("m2")]);

    let error = h
        .revert("m2", Some(RevertOperation::Summarize))
        .expect_err("压缩失败");

    assert!(matches!(error, RevertError::Internal(_)), "实际 {error:?}");
}

// ---- token 补偿 ----

#[test]
fn revert_appends_the_pre_revert_accumulated_usage() {
    let h = harness();
    h.seed(vec![
        user("m1"),
        assistant_with_usage("m2", 10, 20, 3, 4),
        assistant_with_usage("m3", 2, 1, 1, 1),
    ]);

    h.revert("m2", Some(RevertOperation::Conversation))
        .expect("回退成功");

    // 累计值取回退前视图全部消息：37 + 5。
    assert_eq!(h.accumulated_tokens_entries(), vec![42]);
    let kinds: Vec<String> = h
        .backend
        .append_calls()
        .into_iter()
        .map(|call| call.kind)
        .collect();
    assert_eq!(kinds, vec!["session-tokens-accumulated"]);
}

#[test]
fn summarize_does_not_append_token_compensation() {
    let h = build(
        FakeHistory::default(),
        None,
        Some(FakeCompact::default()),
        Some(model_ref("model-x")),
    );
    h.seed(vec![assistant_with_usage("m2", 1, 1, 1, 1)]);

    h.revert("m2", Some(RevertOperation::Summarize))
        .expect("summarize 成功");

    assert!(
        h.backend.append_calls().is_empty(),
        "summarize 不写 token 补偿"
    );
}

#[test]
fn token_compensation_failure_does_not_fail_the_revert() {
    let h = harness();
    h.seed(vec![user("m1"), assistant_with_usage("m2", 1, 1, 1, 1)]);
    h.backend.fail_append(true);

    let result = h
        .revert("m2", Some(RevertOperation::Conversation))
        .expect("补偿失败只 warn");

    assert_eq!(result.revert.removed_message_ids, ids(&["m2"]));
    assert_eq!(h.view_ids(), vec!["m1"]);
}

// ---- 轮内检查点 ----

#[test]
fn checkpoint_resolves_the_cut_message_and_forwards_it() {
    let h = harness();
    h.seed(vec![user("m1"), assistant("m2"), tool("m3")]);
    let request = CheckpointRequest {
        session_id: h.sid(),
        message_id: MessageId("m3".into()),
        reason: "stop".into(),
        label: Some("after-tool".into()),
        cut_message_id: None,
        step_id: Some("step-7".into()),
    };

    futures_executor::block_on(h.revert.checkpoint(request)).expect("检查点成功");

    let calls = h.history.checkpoint_calls();
    assert_eq!(calls.len(), 1);
    // 从 m3 向前回溯最后一条 assistant/user 消息：跳过 tool 角色命中 m2。
    assert_eq!(calls[0].cut_message_id, Some(MessageId("m2".into())));
    assert_eq!(calls[0].session_id, h.sid());
    assert_eq!(calls[0].message_id, MessageId("m3".into()));
    assert_eq!(calls[0].reason, "stop");
    assert_eq!(calls[0].label.as_deref(), Some("after-tool"));
    assert_eq!(calls[0].step_id.as_deref(), Some("step-7"));
}

#[test]
fn explicit_cut_message_id_is_forwarded_unchanged() {
    let h = harness();
    h.seed(vec![user("m1"), assistant("m2")]);
    let request = CheckpointRequest {
        session_id: h.sid(),
        message_id: MessageId("m2".into()),
        reason: "user_message".into(),
        label: None,
        cut_message_id: Some(MessageId("m1".into())),
        step_id: None,
    };

    futures_executor::block_on(h.revert.checkpoint(request)).expect("检查点成功");

    let calls = h.history.checkpoint_calls();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].cut_message_id, Some(MessageId("m1".into())));
}

#[test]
fn compact_in_progress_blocks_non_user_checkpoints_only() {
    let h = harness();
    h.seed(vec![user("m1"), assistant("m2")]);
    h.revert.set_compact_in_progress(true);

    let blocked = CheckpointRequest {
        session_id: h.sid(),
        message_id: MessageId("m2".into()),
        reason: "stop".into(),
        label: None,
        cut_message_id: Some(MessageId("m1".into())),
        step_id: None,
    };
    futures_executor::block_on(h.revert.checkpoint(blocked)).expect("跳过也返回 Ok");
    assert!(
        h.history.checkpoint_calls().is_empty(),
        "压缩期跳过非用户检查点"
    );

    // user_message 恒放行。
    let allowed = CheckpointRequest {
        session_id: h.sid(),
        message_id: MessageId("m2".into()),
        reason: "user_message".into(),
        label: None,
        cut_message_id: Some(MessageId("m1".into())),
        step_id: None,
    };
    futures_executor::block_on(h.revert.checkpoint(allowed)).expect("用户检查点放行");
    assert_eq!(h.history.checkpoint_calls().len(), 1);

    // 压缩结束后恢复放行。
    h.revert.set_compact_in_progress(false);
    let resumed = CheckpointRequest {
        session_id: h.sid(),
        message_id: MessageId("m1".into()),
        reason: "stop".into(),
        label: None,
        cut_message_id: Some(MessageId("m1".into())),
        step_id: None,
    };
    futures_executor::block_on(h.revert.checkpoint(resumed)).expect("检查点放行");
    assert_eq!(h.history.checkpoint_calls().len(), 2);
}

#[test]
fn checkpoints_are_serialized() {
    let h = harness();
    h.seed(vec![user("m1"), assistant("m2")]);
    let request = |message_id: &str| CheckpointRequest {
        session_id: h.sid(),
        message_id: MessageId(message_id.into()),
        reason: "stop".into(),
        label: None,
        cut_message_id: Some(MessageId("m1".into())),
        step_id: None,
    };

    let first = h.revert.checkpoint(request("m1"));
    let second = h.revert.checkpoint(request("m2"));
    let (first, second) = futures_executor::block_on(futures_util::future::join(first, second));
    first.expect("第一次检查点成功");
    second.expect("第二次检查点成功");

    // 串行化：enter/exit 成对出现，不交错。
    assert_eq!(
        h.history.sequence(),
        vec!["enter:m1", "exit:m1", "enter:m2", "exit:m2"]
    );
}

#[test]
fn checkpoint_failure_is_reported_for_warn_degradation() {
    let h = harness_with(FakeHistory::with_checkpoint_error(HistoryError::Io(
        "disk full".into(),
    )));
    h.seed(vec![user("m1")]);
    let request = CheckpointRequest {
        session_id: h.sid(),
        message_id: MessageId("m1".into()),
        reason: "stop".into(),
        label: None,
        cut_message_id: Some(MessageId("m1".into())),
        step_id: None,
    };

    let error = futures_executor::block_on(h.revert.checkpoint(request)).expect_err("转发失败");
    assert!(matches!(error, RevertError::Io(_)), "实际 {error:?}");
}

// ---- Cordis 适配 ----

/// 把测试内的 [`FakeHistory`] 发布为 `SessionHistoryService` 的插件。
struct FakeHistoryPlugin;

impl Plugin for FakeHistoryPlugin {
    type Config = FakeHistory;
    type Input = FakeHistory;
    type PrepareError = Infallible;
    type ApplyError = ResourceError;

    fn name(&self) -> &str {
        SessionHistoryService::NAME
    }

    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(config)
    }

    async fn apply(
        &self,
        ctx: PluginRunContext,
        history: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        ctx.provide(Arc::new(SessionHistoryService {
            api: Box::new(history.clone()),
        }))?;
        Ok(())
    }
}

/// 把给入的 `TranscriptService` 句柄发布出去的插件。
struct FakeTranscriptPlugin;

impl Plugin for FakeTranscriptPlugin {
    type Config = Arc<TranscriptService>;
    type Input = Arc<TranscriptService>;
    type PrepareError = Infallible;
    type ApplyError = ResourceError;

    fn name(&self) -> &str {
        TranscriptService::NAME
    }

    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(config)
    }

    async fn apply(
        &self,
        ctx: PluginRunContext,
        transcript: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        ctx.provide(Arc::clone(transcript))?;
        Ok(())
    }
}

/// 发布运行时状态假件的插件。
struct FakeRuntimePlugin;

impl Plugin for FakeRuntimePlugin {
    type Config = VisibilityStatus;
    type Input = VisibilityStatus;
    type PrepareError = Infallible;
    type ApplyError = ResourceError;

    fn name(&self) -> &str {
        AgentRuntimeService::NAME
    }

    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(config)
    }

    async fn apply(
        &self,
        ctx: PluginRunContext,
        status: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        ctx.provide(Arc::new(AgentRuntimeService {
            api: Box::new(FakeRuntime { status: *status }),
        }))?;
        Ok(())
    }
}

/// 等待条件成立（事件经微任务队列投递，需要推进运行时）。
async fn wait_until(mut condition: impl FnMut() -> bool) {
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while !condition() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("condition was not met in time");
}

/// 让出若干次执行权：用于没有直接观测点、只能依赖投递完成的监听器。
async fn settle() {
    for _ in 0..200 {
        tokio::task::yield_now().await;
    }
}

#[tokio::test]
async fn cordis_adapter_publishes_the_service_and_emits_public_events() {
    let (runtime, context) = runtime();
    let fake = Arc::new(FakeSession::new());
    let session_fiber = context
        .spawn(PreparedPlugin::prepare(FakeSessionPlugin, fake.clone()).unwrap())
        .await
        .unwrap();
    let history = FakeHistory::default();
    let history_fiber = context
        .spawn(PreparedPlugin::prepare(FakeHistoryPlugin, history.clone()).unwrap())
        .await
        .unwrap();
    let backend = InMemoryBackend::new();
    let transcript_fiber = context
        .spawn(PreparedPlugin::prepare(FakeTranscriptPlugin, transcript_service(&backend)).unwrap())
        .await
        .unwrap();
    let revert_fiber = context
        .spawn(PreparedPlugin::prepare(SessionRevertPlugin, ()).unwrap())
        .await
        .unwrap();

    let sid = SessionId::from("s");
    fake.register(&sid);
    fake.set_messages(vec![user("m1"), assistant("m2")]);

    let (run, run_fiber) = plugin_run_context(&context).await;
    let reverted = Arc::new(Mutex::new(Vec::new()));
    {
        let sink = reverted.clone();
        run.on(
            Listener::<SessionRevertedEvent>::new(
                move |_ctx,
                      envelope: context_management_contracts::EventEnvelope<
                    SessionRevertedPayload,
                >| {
                    let sink = sink.clone();
                    async move {
                        sink.lock().unwrap().push(envelope.properties);
                        Ok(())
                    }
                },
            )
            .options(ListenerOptions::global()),
        )
        .unwrap();
    }

    // 契约服务已发布，调用方只依赖契约即可解析。
    let service = context.service_snapshot::<SessionRevertService>().unwrap();
    let result = service
        .api
        .revert_session(SessionRevertParams {
            session_id: sid.clone(),
            message_id: MessageId("m2".into()),
            part_id: None,
            operation: Some(RevertOperation::Both),
            feedback: None,
        })
        .await
        .expect("回退成功");

    assert_eq!(result.revert.removed_message_ids, ids(&["m2"]));
    assert_eq!(fake.messages_snapshot().len(), 1);
    assert!(service.api.pending_revert(&sid).is_some());
    // 文件回退经发布出来的 session-history 服务编排。
    assert_eq!(history.revert_calls(), vec![(MessageId("m2".into()), None)]);

    // `session-management/message/removed` 由会话视图回退路径发布（本用例的会话假件不发布），这里只验证
    // session-revert 的公共 `session-management/session/reverted` 投递。
    wait_until(|| !reverted.lock().unwrap().is_empty()).await;
    assert_eq!(
        reverted.lock().unwrap()[0].message_id,
        MessageId("m2".into())
    );

    for fiber in [
        revert_fiber,
        run_fiber,
        transcript_fiber,
        history_fiber,
        session_fiber,
    ] {
        fiber.dispose().await.unwrap();
    }
    drop(runtime);
}

#[tokio::test]
async fn turn_end_stage_records_a_checkpoint_for_the_last_message() {
    let (runtime, context) = runtime();
    let fake = Arc::new(FakeSession::new());
    let sid = SessionId::from("s");
    fake.register(&sid);
    fake.set_messages(vec![user("m1"), assistant("m2")]);

    let session_fiber = context
        .spawn(PreparedPlugin::prepare(FakeSessionPlugin, fake.clone()).unwrap())
        .await
        .unwrap();
    let history = FakeHistory::default();
    let history_fiber = context
        .spawn(PreparedPlugin::prepare(FakeHistoryPlugin, history.clone()).unwrap())
        .await
        .unwrap();
    let backend = InMemoryBackend::new();
    let transcript_fiber = context
        .spawn(PreparedPlugin::prepare(FakeTranscriptPlugin, transcript_service(&backend)).unwrap())
        .await
        .unwrap();
    let revert_fiber = context
        .spawn(PreparedPlugin::prepare(SessionRevertPlugin, ()).unwrap())
        .await
        .unwrap();

    // 非 TurnEnd 阶段不触发检查点。
    context
        .emit::<LoopStageEvent>(EventEnvelope::new(
            "stage-turn-start",
            "agent-runtime/loop.stage",
            "2026-12-09T00:00:00.000Z",
            LoopStageNotification {
                session_id: sid.clone(),
                run_id: "run-1".into(),
                turn_id: Some(TurnId::from("turn-1")),
                stage: LoopStage::TurnStart,
            },
        ))
        .unwrap();
    settle().await;
    assert!(
        history.checkpoint_calls().is_empty(),
        "只在 TurnEnd 落检查点"
    );

    context
        .emit::<LoopStageEvent>(EventEnvelope::new(
            "stage-turn-end",
            "agent-runtime/loop.stage",
            "2026-12-09T00:00:00.000Z",
            LoopStageNotification {
                session_id: sid.clone(),
                run_id: "run-1".into(),
                turn_id: Some(TurnId::from("turn-1")),
                stage: LoopStage::TurnEnd,
            },
        ))
        .unwrap();
    wait_until(|| !history.checkpoint_calls().is_empty()).await;

    let calls = history.checkpoint_calls();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].session_id, sid);
    assert_eq!(
        calls[0].message_id,
        MessageId("m2".into()),
        "取最后一条消息"
    );
    assert_eq!(calls[0].reason, "turn_end");
    assert_eq!(calls[0].label, None);
    assert_eq!(calls[0].step_id.as_deref(), Some("turn-1"));
    // 截断点由检查点管理器回溯：m2 本身是 assistant，落回它自己。
    assert_eq!(calls[0].cut_message_id, Some(MessageId("m2".into())));

    for fiber in [revert_fiber, transcript_fiber, history_fiber, session_fiber] {
        fiber.dispose().await.unwrap();
    }
    drop(runtime);
}

#[tokio::test]
async fn compaction_events_toggle_the_checkpoint_gate() {
    let (runtime, context) = runtime();
    let fake = Arc::new(FakeSession::new());
    let sid = SessionId::from("s");
    fake.register(&sid);
    fake.set_messages(vec![user("m1"), assistant("m2")]);

    let session_fiber = context
        .spawn(PreparedPlugin::prepare(FakeSessionPlugin, fake.clone()).unwrap())
        .await
        .unwrap();
    let history = FakeHistory::default();
    let history_fiber = context
        .spawn(PreparedPlugin::prepare(FakeHistoryPlugin, history.clone()).unwrap())
        .await
        .unwrap();
    let backend = InMemoryBackend::new();
    let transcript_fiber = context
        .spawn(PreparedPlugin::prepare(FakeTranscriptPlugin, transcript_service(&backend)).unwrap())
        .await
        .unwrap();
    let revert_fiber = context
        .spawn(PreparedPlugin::prepare(SessionRevertPlugin, ()).unwrap())
        .await
        .unwrap();

    let service = context.service_snapshot::<SessionRevertService>().unwrap();
    let checkpoint = |reason: &str| CheckpointRequest {
        session_id: sid.clone(),
        message_id: MessageId("m2".into()),
        reason: reason.to_owned(),
        label: None,
        cut_message_id: Some(MessageId("m1".into())),
        step_id: None,
    };

    // 压缩开始：非用户检查点被门控跳过。
    context
        .emit::<CompactionStartedEvent>(envelope_for::<CompactionStartedEvent, _>(
            &sid.clone(),
            CompactionStarted {
                operation_id: "op-1".to_owned(),
                trigger: CompactTrigger::Manual,
            },
        ))
        .unwrap();
    settle().await;
    service
        .api
        .checkpoint(checkpoint("stop"))
        .await
        .expect("门控跳过也返回 Ok");
    assert!(
        history.checkpoint_calls().is_empty(),
        "压缩期跳过非用户检查点"
    );

    // 压缩结束：恢复放行。
    context
        .emit::<CompactionEndedEvent>(envelope_for::<CompactionEndedEvent, _>(
            &sid.clone(),
            CompactionEnded {
                operation_id: "op-1".to_owned(),
                message_id: None,
                reason: CompactionEndReason::Auto,
                trigger: CompactTrigger::Auto,
                recent: None,
                error: None,
                pre_tokens: None,
                post_tokens: None,
                summary_text: None,
            },
        ))
        .unwrap();
    settle().await;
    service
        .api
        .checkpoint(checkpoint("stop"))
        .await
        .expect("压缩结束后放行");
    assert_eq!(history.checkpoint_calls().len(), 1);

    for fiber in [revert_fiber, transcript_fiber, history_fiber, session_fiber] {
        fiber.dispose().await.unwrap();
    }
    drop(runtime);
}

// ---- HTTP 端点 ----

/// 一次 HTTP 响应：状态码与 JSON 正文。
async fn send(router: axum::Router, path: &str, body: &str) -> (u16, serde_json::Value) {
    use axum::body::Body;
    use http_body_util::BodyExt;
    use tower::ServiceExt;

    let request = axum::http::Request::builder()
        .method(axum::http::Method::POST)
        .uri(path)
        .header(axum::http::header::CONTENT_TYPE, "application/json")
        .body(Body::from(body.to_owned()))
        .unwrap();
    let response = router.oneshot(request).await.unwrap();
    let status = response.status().as_u16();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null),
    )
}

#[tokio::test]
async fn http_revert_endpoint_returns_the_reverted_session() {
    for version in ["v1", "v2"] {
        assert_revert_response(version).await;
    }
}

async fn assert_revert_response(version: &str) {
    use agent_plugin_http::Method;

    let (runtime, context) = runtime();
    let fake = Arc::new(FakeSession::new());
    let sid = SessionId::from("s");
    fake.register(&sid);
    fake.set_messages(vec![user("m1"), assistant("m2")]);

    let routes = support::http::RecordedRoutes::default();
    let http_fiber = context
        .spawn(
            PreparedPlugin::prepare(
                support::http::FakeHttpPlugin {
                    routes: routes.clone(),
                },
                (),
            )
            .unwrap(),
        )
        .await
        .unwrap();
    let session_fiber = context
        .spawn(PreparedPlugin::prepare(FakeSessionPlugin, fake.clone()).unwrap())
        .await
        .unwrap();
    let history = FakeHistory::default();
    let history_fiber = context
        .spawn(PreparedPlugin::prepare(FakeHistoryPlugin, history.clone()).unwrap())
        .await
        .unwrap();
    let backend = InMemoryBackend::new();
    let transcript_fiber = context
        .spawn(PreparedPlugin::prepare(FakeTranscriptPlugin, transcript_service(&backend)).unwrap())
        .await
        .unwrap();
    let revert_fiber = context
        .spawn(PreparedPlugin::prepare(SessionRevertPlugin, ()).unwrap())
        .await
        .unwrap();

    assert!(
        support::http::wait_for_routes(&routes, 2).await,
        "v1 与 v2 各注册一条回退路由"
    );
    let router = routes
        .router(
            Method::POST,
            &format!("/api/{version}/session/{{sessionID}}/revert"),
        )
        .expect("回退路由");
    let path = format!("/api/{version}/session/s/revert");
    let (status, body) = send(router.clone(), &path, r#"{"messageID":"m2"}"#).await;
    assert_eq!(status, 200, "{body}");
    let parsed: core_wire::responses::session::SessionRevertResponse200 =
        serde_json::from_value(body.clone()).expect("response matches the revert contract");
    assert_eq!(parsed.id, "s");
    let revert = parsed.revert.expect("response carries the nested revert");
    assert_eq!(revert.message_id, "m2");
    assert_eq!(revert.operation.as_deref(), Some("both"));
    assert_eq!(revert.diff, None);
    assert_eq!(revert.removed_message_ids, Some(vec!["m2".to_owned()]));
    assert!(
        body.get("session").is_none(),
        "response is not a wrapper: {body}"
    );
    assert_eq!(body["id"], "s");
    assert_eq!(body["revert"]["messageID"], "m2");
    assert_eq!(body["revert"]["operation"], "both");
    assert!(body["revert"].get("diff").is_none());
    assert_eq!(
        body["revert"]["removedMessageIds"],
        serde_json::json!(["m2"])
    );
    assert_eq!(fake.messages_snapshot().len(), 1);
    assert_eq!(history.revert_calls(), vec![(MessageId("m2".into()), None)]);

    // 目标消息不存在 → 404。
    let (status, body) = send(router.clone(), &path, r#"{"operation":"conversation"}"#).await;
    assert_eq!(status, 400, "{body}");
    assert_eq!(
        body["error"]["details"]["validation_errors"][0]["path"][0], "messageID",
        "{body}"
    );
    let (status, body) = send(router, &path, r#"{"messageID":"missing"}"#).await;
    assert_eq!(status, 404, "{body}");
    assert_eq!(body["error"]["code"], "not_found");

    for fiber in [
        revert_fiber,
        transcript_fiber,
        history_fiber,
        session_fiber,
        http_fiber,
    ] {
        fiber.dispose().await.unwrap();
    }
    drop(runtime);
}

#[tokio::test]
async fn http_revert_endpoint_maps_busy_to_conflict() {
    use agent_plugin_http::Method;

    let (runtime, context) = runtime();
    let fake = Arc::new(FakeSession::new());
    let sid = SessionId::from("s");
    fake.register(&sid);
    fake.set_messages(vec![user("m1"), assistant("m2")]);

    let routes = support::http::RecordedRoutes::default();
    let http_fiber = context
        .spawn(
            PreparedPlugin::prepare(
                support::http::FakeHttpPlugin {
                    routes: routes.clone(),
                },
                (),
            )
            .unwrap(),
        )
        .await
        .unwrap();
    let session_fiber = context
        .spawn(PreparedPlugin::prepare(FakeSessionPlugin, fake.clone()).unwrap())
        .await
        .unwrap();
    let history = FakeHistory::default();
    let history_fiber = context
        .spawn(PreparedPlugin::prepare(FakeHistoryPlugin, history.clone()).unwrap())
        .await
        .unwrap();
    let backend = InMemoryBackend::new();
    let transcript_fiber = context
        .spawn(PreparedPlugin::prepare(FakeTranscriptPlugin, transcript_service(&backend)).unwrap())
        .await
        .unwrap();
    let runtime_fiber = context
        .spawn(PreparedPlugin::prepare(FakeRuntimePlugin, VisibilityStatus::Busy).unwrap())
        .await
        .unwrap();
    let revert_fiber = context
        .spawn(PreparedPlugin::prepare(SessionRevertPlugin, ()).unwrap())
        .await
        .unwrap();

    assert!(support::http::wait_for_routes(&routes, 2).await);
    let v2 = routes
        .router(Method::POST, "/api/v2/session/{sessionID}/revert")
        .expect("v2 回退路由");
    let (status, body) = send(v2, "/api/v2/session/s/revert", r#"{"messageID":"m2"}"#).await;
    assert_eq!(status, 409, "{body}");
    assert_eq!(body["error"]["code"], "conflict");
    assert_eq!(fake.messages_snapshot().len(), 2, "busy 不产生副作用");

    for fiber in [
        revert_fiber,
        runtime_fiber,
        transcript_fiber,
        history_fiber,
        session_fiber,
        http_fiber,
    ] {
        fiber.dispose().await.unwrap();
    }
    drop(runtime);
}

/// 黑盒链路：真实 session-history + 真实 file-backup + 真实回退编排。
///
/// 子会话执行一次编辑（`tool.execute.result` 的契约形态，caller 是子会话），变更记在**子会话**
/// 名下；父会话只回退自己的消息（`code`），子会话改过的文件也必须被写回编辑前内容。
#[tokio::test]
async fn a_parent_revert_restores_a_child_session_file_change() {
    use codeagent_plugin_session_management::codeagent::file_backup::{
        FileBackup, FileHistoryStore, NoopFileBackupEvents,
    };
    use codeagent_plugin_session_management::codeagent::session_history::SessionHistory;
    let dir = tempfile::tempdir().expect("tempdir");
    let workspace = dir.path().join("ws");
    std::fs::create_dir_all(&workspace).expect("workspace");
    let file = workspace.join("child.txt");
    // 工具已完成写入：相当于子代理 Edit 之后的磁盘状态，编辑前内容是 `alpha`。
    std::fs::write(&file, "beta\n").expect("edited file");

    let parent = SessionId::from("parent");
    let child = SessionId::from("child");
    let session = Arc::new(FakeSession::new());
    session.register(&parent);
    session.register(&child);
    let mut anchor_message = assistant("m2");
    anchor_message.head_mut().timestamp = "2026-12-14T10:00:00Z".to_owned();
    session.set_messages(vec![user("m1"), anchor_message]);
    session
        .change_cwd(&parent, workspace.clone())
        .expect("parent cwd");
    session
        .change_cwd(&child, workspace.clone())
        .expect("child cwd");
    let session_service = Arc::new(SessionService {
        api: Box::new((*session).clone()),
    });

    // 真实 session-history + 真实 file-backup：子会话的变更按工具运行所在会话落库。
    let history = Arc::new(SessionHistoryService {
        api: Box::new(SessionHistory::new()),
    });
    let store = FileHistoryStore::open_in_memory().expect("file history store");
    let backup = FileBackup::new(
        store,
        Arc::clone(&session_service),
        Arc::clone(&history),
        Arc::new(NoopFileBackupEvents),
    )
    .with_backup_root(dir.path().join("file-history"));
    history
        .api
        .register_backup_service(Box::new(backup.clone()))
        .expect("register file backup service");
    backup
        .on_tool_result(&child_edit_result(&child, &file))
        .await
        .expect("record the child edit");
    assert_eq!(
        std::fs::read_to_string(&file).expect("read edited file"),
        "beta\n"
    );

    // 子代理端口报告「锚点之后派发」的子会话。
    let subagent = Arc::new(scope_ports::FakeSubagent::new());
    subagent.with_task(&parent, "child", instant("2026-12-14T10:30:00Z"));
    let events = Arc::new(RecordingEvents::default());
    let backend = InMemoryBackend::new();
    let revert = SessionRevert::new(
        Arc::clone(&session_service),
        Arc::clone(&history),
        events,
        transcript_service(&backend),
    )
    .with_subagent_scope(scope_ports::coordination(&subagent));

    let result = revert
        .revert_session(SessionRevertParams {
            session_id: parent.clone(),
            message_id: MessageId("m2".into()),
            part_id: None,
            operation: Some(RevertOperation::Both),
            feedback: None,
        })
        .await
        .expect("both revert succeeds");

    assert_eq!(
        std::fs::read_to_string(&file).expect("read restored file"),
        "alpha\n",
        "父会话回退必须把子会话改过的文件写回编辑前内容"
    );
    let stats = result.revert.diff.expect("diff stats");
    assert!(
        stats
            .files_changed
            .iter()
            .any(|path| path.ends_with("child.txt")),
        "回退报告应包含子会话改过的文件：{:?}",
        stats.files_changed
    );
}

/// 子会话执行一次 `Edit` 后的工具结果：caller 指向执行它的会话（子会话）。
fn child_edit_result(session: &SessionId, file: &std::path::Path) -> ToolInvocationResult {
    let caller = ToolAuthority::default()
        .caller(AgentId::new("agent-child"), session.clone(), Vec::new())
        .expect("trusted caller");
    let call = Arc::new(ToolCall {
        call_id: ToolCallId::new("call-child-edit"),
        name: ToolName::new("Edit").expect("tool name"),
        arguments: serde_json::Value::Null,
    });
    let arguments = serde_json::json!({
        "file_path": file.to_string_lossy(),
        "old_string": "alpha",
        "new_string": "beta",
    });
    ToolInvocationResult::new(
        call,
        caller.reference(),
        Some(Arc::new(arguments)),
        None,
        Ok(ToolOutcome::Completed(ToolResult::text("edited child.txt"))),
        ToolExecutionState::Returned,
    )
    .with_file_edits(vec![ToolFileEdit::Changed {
        path: file.to_string_lossy().into_owned(),
    }])
}
