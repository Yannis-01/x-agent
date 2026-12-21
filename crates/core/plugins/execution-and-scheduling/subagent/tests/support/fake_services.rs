//! 上游服务的内存替身：代理运行时、会话、子代理定义目录、任务运行时与会话分叉。
//!
//! 替身只实现本次交付用到的那部分行为，其余方法一律 `unreachable!`：一旦执行层多调了
//! 一个不在契约内的操作，测试会立刻炸在调用点，而不是静默通过。每个替身都可 `Clone`
//! 并共享同一份状态，因此用例既能把替身塞进 `Arc` 包装的真实服务，又能拿回句柄断言。
//!
//! 运行时代替身的核心职责是**逐字段**比较同一 `agent_id` 的 `AgentOptions`：契约要求
//! 复用实例时选项必须与首次受理一致，不一致就返回
//! [`AgentError::AgentOptionsConflict`]。这正好覆盖“同一子代理身份被两次派发”的差异场景。
//!
//! 任务运行时替身回答两类问题：宿主到底有没有后台能力（[`FakeTaskRuntime`] 的可用性），
//! 以及执行层在受理后登记/推进/结算了哪些任务。会话替身（[`FakeSession`]）在创建与打开之外
//! 还记录每次 `fork_session` 的源会话与 `ForkOptions`，并允许用例脚本化成功结果或 `ForkError`
//! ——继承型的关键契约是**拒绝发生在分叉之前**、分叉之后父链接必须与请求一致。
//!
//! 团队持久化的三个替身放在文件末尾：[`DiskFileStore`] 直连真实临时目录（团队档案与消息箱
//! 需要真的目录、真的字节与真的文件名），[`DiskJsonl`] 直连磁盘保存 JSONL（好让"损坏的行"
//! 可表达），[`FakeSessionMeta`] 保存会话元数据投影并允许脚本化"会话已关闭"。
//!
//! 装配（`tests/plugin.rs`）还需要三个契约级替身：[`FakeToolRuntime`] 是 `ToolRuntimeService`
//! 的完整后端（登记、注销、排空、准备与调用），[`FakeAttachments`] 记录静态段与序列化器注册，
//! [`FakeFeatureFlags`] 按脚本回答特性开关。三者都只是"契约形状"的替身，不模拟真实实现的
//! 调度：工具调用在一次 `invoke` 里跑完，静态段按注册顺序求值。

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use configuration_and_feature_flags_contracts::{
    FeatureAttributes, FeatureEvaluation, FeatureFlagBackend, FeatureFlagSdk, FeatureSource,
};
use context_management_contracts::context::context_attachments::{
    AttachmentCollectPayload, AttachmentContext, AttachmentSectionHandle,
    AttachmentSerializeService, ContextAttachmentsApi, StaticAttachmentProvider,
};
use context_management_contracts::context::service::context_attachments::ContextAttachmentsService;
use fs_contracts::{
    FileStore, FsDeleteOutcome, FsDirEntry, FsEditOutcome, FsEditRequest, FsEntryType, FsError,
    FsErrorCode, FsFuture, FsMoveOptions, FsMoveOutcome, FsMutationGuard, FsPatchHunk, FsPathStat,
    FsStat, FsTarget, FsTargetKey, FsTextRead, FsTextStream, FsVersion, FsWatchCallback,
    FsWatchHandle, FsWriteIntent, FsWriteOperation, FsWriteOutcome, Url,
};
use serde_json::Value;
use storage_contracts::services::StorageService;
use storage_contracts::storage::{
    DatabaseHandle, DatabaseOpener, FileBackend, JsonlBackend, JsonlRepairReport, StorageError,
    StorageFuture, StorageStage,
};
use tokio::sync::watch;
use tool_execution_contracts::{
    ScopeKey, ToolAccessPolicy, ToolAfterBinding, ToolAfterRegistration, ToolAskBinding,
    ToolAskRegistration, ToolBeforeBinding, ToolBeforeRegistration, ToolBodyOutput, ToolCall,
    ToolCallContext, ToolCatalog, ToolDefinition, ToolExecution, ToolExecutionBinding,
    ToolExecutionFeedback, ToolExecutionMode, ToolExecutionRegistration, ToolExecutionState,
    ToolGateway, ToolGuardBinding, ToolGuardRegistration, ToolInfo, ToolInputRewriteBinding,
    ToolInputRewriteRegistration, ToolInvocationResult, ToolName, ToolOutcome, ToolPreparation,
    ToolPreparationFuture, ToolPreparedCall, ToolPreparedData, ToolRegistration,
    ToolRegistrationOptions, ToolRegistrationOwner, ToolRuntimeBackend, ToolRuntimeError,
    ToolRuntimeFuture, ToolRuntimeService, ToolSchemaQuery, ToolSchemaSnapshot, ToolSourceId,
};

use agent_runtime_contracts::execution_and_scheduling::{
    AbortDisposition, AbortReceipt, AgentError, AgentId, AgentOptions, AgentSnapshot, AgentState,
    AgentStatus, LoopError, LoopOutcome, LoopStatus, NotProcessedReason, RunAgentReceipt,
    RunAgentRequest, RunDisposition, RunId, RunReport, RuntimeLifecycle, ShutdownMode,
    SubmissionId, SubmissionOutcome, SubmissionReport, UsageSummary, VisibilityStatus,
};
use agent_runtime_contracts::services::execution_and_scheduling::{
    AgentRuntimeApi, AgentRuntimeService,
};
use context_management_contracts::session::service::SessionMetaService;
use context_management_contracts::session::service::SessionService;
use context_management_contracts::session::session_meta::{
    DeleteSessionMetaParams, META_PROJECTION_VERSION, MetaChangedEntry, MetaError, MetaKey,
    MetaReceipt, MetaSnapshot, MetaValue, SessionMetaApi, SessionMetaLifecycle,
    SetSessionMetaParams,
};
use context_management_contracts::session::{
    AppendMessageError, AttachmentMessage, CloseReport, CreateSessionParams,
    CrossProjectResumeResult, DeleteMessageError, ExportResponse, ForkError, ForkOptions,
    ForkOutcome, InsertMessageError, ListSessionsParams, Message, MessageId, MessageRange,
    MessageRevision, MessageView, ReplaceMessageError, ResetMessagesError, RewindMessageError,
    SessionApi, SessionCloseReason, SessionContext, SessionDirectory, SessionError, SessionHandle,
    SessionInfo, SessionLogEntry, SessionResponse,
};
use context_management_contracts::transcript::transcript::MetadataEventSource;
use context_management_contracts::{BoxFuture, SessionId};
use core_contracts::CancellationToken;
use core_contracts::structured_model::AdapterMessage;
use subagent_contracts::SubagentError;
use subagent_contracts::ports::{
    CancelHook, CancelOrigin, OutputRef, TaskError, TaskHandle, TaskId, TaskProgress,
    TaskRegistration, TaskRegistrationReceipt, TaskRuntimePort, TaskStatus, TaskTerminalResult,
    TaskTerminalStatus,
};
use subagent_contracts::subagent::{
    SubagentMetadata, SubagentMetadataLocation, SubagentMetadataStore,
};
use subagent_contracts::{SubagentWorkspacePort, WorkspaceLease, WorkspaceRelease};
use subagent_management_contracts::{
    AgentCatalogError, AgentConfig, AgentDefinition, AgentFields, AgentPermissionMode,
    AgentProvider, AgentProviderId, AgentSource, SubagentCatalogBackend, SubagentCatalogService,
};

/// 默认脚本化回复：同步派发的常规成功路径。
const DEFAULT_REPLY: &str = "done";

/// 跨替身的调用顺序记录：终止链路要断言"中断 → 释放 → 停止"的分步顺序。
///
/// 两个替身各自只看得见自己那一半调用；把同一份记录挂到它们身上之后，用例拿到的是一条按发生
/// 顺序排列的事件名列表。事件名固定，不带参数（参数从各自的记录接口读）。
#[derive(Clone, Default)]
pub struct CallLog {
    /// 按发生顺序记录的事件名。
    events: Arc<Mutex<Vec<String>>>,
}

impl CallLog {
    /// 构造一份空记录。
    pub fn new() -> Self {
        Self::default()
    }

    /// 记录一个事件名。
    pub fn record(&self, event: &str) {
        self.events.lock().unwrap().push(event.to_owned());
    }

    /// 按发生顺序返回全部事件名。
    pub fn events(&self) -> Vec<String> {
        self.events.lock().unwrap().clone()
    }
}

/// 在途等待的守卫：`wait_submission` 返回或被丢弃时各减一次在途计数。
///
/// 用守卫而不是在返回前手工减一，是为了覆盖"future 被丢弃"这条路径：成员终止与代次退出都是
/// 通过丢弃结算 future 取消轮次的，那正是用例要观察的时刻。
struct InFlightWait(Arc<AtomicUsize>);

impl Drop for InFlightWait {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

/// 内存代理运行时：记录每次受理的请求，按脚本给出提交终态。
///
/// 除受理与等待之外，它还记录 `abort`/`dispose` 的调用（终止链路要断言“先中断、后结算”），
/// 并允许用例把 `wait_submission` 挂起来制造“运行在途”的时点。
#[derive(Clone)]
pub struct FakeAgentRuntime {
    /// 共享状态；克隆只复制这个 `Arc`。
    state: Arc<RuntimeState>,
}

/// 替身的共享状态。
struct RuntimeState {
    /// 已受理的提交，按受理顺序。
    requests: Mutex<Vec<RunAgentRequest>>,
    /// 每个子代理身份首次受理时的选项；同身份后续提交必须逐字段一致。
    accepted_options: Mutex<BTreeMap<AgentId, AgentOptions>>,
    /// 已受理提交的脚本化终态，按提交标识索引。
    outcomes: Mutex<BTreeMap<SubmissionId, SubmissionOutcome>>,
    /// 下一条脚本化终态；每次受理都取当时的快照。
    next_outcome: Mutex<SubmissionOutcome>,
    /// `run_agent` 要返回的错误；`None` 表示正常受理。
    run_error: Mutex<Option<AgentError>>,
    /// `wait_submission` 要返回的错误；`None` 表示正常结算。
    wait_error: Mutex<Option<AgentError>>,
    /// 已受理提交的计数，用来生成提交标识。
    accepted: AtomicUsize,
    /// `wait_submission` 的调用次数：后台形态不该等待，用例靠它断言这一点。
    waits: AtomicUsize,
    /// `wait_submission` 收到的（会话, 提交）对，按调用顺序。
    ///
    /// 会话参数是对外可观察的事实：继承型的运行落在分叉出来的子会话上，等待必须取它而不是父会话。
    wait_requests: Mutex<Vec<(SessionId, SubmissionId)>>,
    /// 快照的交互式语义；`None` 时按 `true`（与契约缺省一致）。
    interactive: Mutex<Option<bool>>,
    /// 当前**在途**的 `wait_submission` 调用数（进入加一、future 被丢弃或返回时减一）。
    ///
    /// 它是"轮次还在等终态"的可观察事实：调用被取消（结算 future 被丢弃）时计数随之归零，
    /// 用例因此能区分"轮次被取消"与"轮次仍在等"——代次清理与成员终止都靠它断言。
    in_flight_waits: Arc<AtomicUsize>,
    /// 被 `abort` 中断过的会话标识，按调用顺序。
    aborts: Mutex<Vec<SessionId>>,
    /// 被 `dispose` 释放过的会话标识，按调用顺序。
    disposes: Mutex<Vec<SessionId>>,
    /// 非 `None` 时 `wait_submission` 挂起，直到用例放行；用来制造“运行在途”的时点。
    wait_gate: Mutex<Option<Arc<tokio::sync::Semaphore>>>,
    /// 非 `None` 时 `run_agent` 在受理之前挂起，直到用例放行。
    ///
    /// 用来把派生停在"已通过台账检查、还没有登记台账"的窗口里：用例可在此期间关闭台账，
    /// 覆盖"登记了任务但没有任何监控任务"的失败收场路径。
    run_gate: Mutex<Option<Arc<tokio::sync::Semaphore>>>,
    /// 进入 `run_agent` 的次数（含被 [`FakeAgentRuntime::hold_runs`] 挂住的调用）。
    run_entries: AtomicUsize,
    /// 为真时 `abort` 放行挂起的等待，并等它们真的收场再返回：模拟“中断即交付终态”。
    ///
    /// 这是终止竞态用例需要的时序：终止在 `abort` 之前认领记录，`abort` 期间监控任务从运行报告
    /// 醒来并结算，因此走到的是“报告与终止同时发生”的那条路径，而不是被 `hold_waits` 强行压住。
    abort_settles_waits: AtomicBool,
    /// 脚本化的对外状态：团队的唤醒判定会查它，未脚本化时 `status` 直接炸在调用点。
    status: Mutex<Option<VisibilityStatus>>,
    /// `status` 要在下一次调用返回的错误；取用后清空，只生效一次。
    status_error: Mutex<Option<AgentError>>,
    /// 可选的跨替身调用顺序记录：终止链路用 `abort`/`dispose` 事件断言顺序。
    log: Mutex<Option<CallLog>>,
    /// `abort` 要返回的错误；`None` 表示正常受理。取用后清空，只生效一次。
    abort_error: Mutex<Option<AgentError>>,
}

impl Default for FakeAgentRuntime {
    /// 默认脚本是一条成功报告：`Completed`，回复 [`DEFAULT_REPLY`]，两条工具调用。
    fn default() -> Self {
        Self {
            state: Arc::new(RuntimeState {
                requests: Mutex::new(Vec::new()),
                accepted_options: Mutex::new(BTreeMap::new()),
                outcomes: Mutex::new(BTreeMap::new()),
                next_outcome: Mutex::new(completed_outcome(Some(DEFAULT_REPLY), default_usage())),
                run_error: Mutex::new(None),
                wait_error: Mutex::new(None),
                accepted: AtomicUsize::new(0),
                waits: AtomicUsize::new(0),
                wait_requests: Mutex::new(Vec::new()),
                interactive: Mutex::new(None),
                in_flight_waits: Arc::new(AtomicUsize::new(0)),
                aborts: Mutex::new(Vec::new()),
                disposes: Mutex::new(Vec::new()),
                wait_gate: Mutex::new(None),
                run_gate: Mutex::new(None),
                run_entries: AtomicUsize::new(0),
                abort_settles_waits: AtomicBool::new(false),
                status: Mutex::new(None),
                status_error: Mutex::new(None),
                log: Mutex::new(None),
                abort_error: Mutex::new(None),
            }),
        }
    }
}

impl FakeAgentRuntime {
    /// 构造一个使用默认成功脚本的替身。
    pub fn new() -> Self {
        Self::default()
    }

    /// 把一份跨替身调用记录挂到本替身上：之后的 `abort`/`dispose` 各记一条事件。
    pub fn attach_log(&self, log: CallLog) {
        *self.state.log.lock().unwrap() = Some(log);
    }

    /// 按受理顺序返回全部提交请求。
    pub fn requests(&self) -> Vec<RunAgentRequest> {
        self.state.requests.lock().unwrap().clone()
    }

    /// 提交给某个会话的全部请求，按受理顺序。
    ///
    /// 成员轮次结算后的 leader 唤醒断言用它：唤醒是对 **leader 会话**的一次
    /// `run_agent(steer = Some(true))`，与成员自己的首轮提交分属不同会话。
    pub fn requests_for(&self, session: &SessionId) -> Vec<RunAgentRequest> {
        self.state
            .requests
            .lock()
            .unwrap()
            .iter()
            .filter(|request| request.session_id == *session)
            .cloned()
            .collect()
    }

    /// `wait_submission` 被调用的次数。
    ///
    /// 后台与继承型在受理后立即返回，不该等待终态；同步形态恰好等待一次。
    pub fn wait_calls(&self) -> usize {
        self.state.waits.load(Ordering::SeqCst)
    }

    /// 按调用顺序返回 `wait_submission` 收到的（会话, 提交）对。
    ///
    /// 继承型用例据此断言等待的是**分叉出来的子会话**：会话参数写错成父会话时，
    /// 只核对提交标识的断言仍然会通过，所以必须把会话也记下来。
    pub fn wait_requests(&self) -> Vec<(SessionId, SubmissionId)> {
        self.state.wait_requests.lock().unwrap().clone()
    }

    /// 当前仍在等终态的 `wait_submission` 调用数。
    ///
    /// 结算 future 被取消（成员终止、代次退出）时这个数会归零，用例据此断言"轮次真的被取消
    /// 了"，而不是只在日志里看见一句告警。
    pub fn in_flight_waits(&self) -> usize {
        self.state.in_flight_waits.load(Ordering::SeqCst)
    }

    /// 按调用顺序返回被 `abort` 中断过的会话标识。
    ///
    /// 终止链路用它断言“先中断活动 Run”，且每次终止只中断一次。
    pub fn aborts(&self) -> Vec<SessionId> {
        self.state.aborts.lock().unwrap().clone()
    }

    /// 按调用顺序返回被 `dispose` 释放过的会话标识。
    ///
    /// 终止链路用它断言“中断之后才结算排队输入”，且每次终止只结算一次。
    pub fn disposes(&self) -> Vec<SessionId> {
        self.state.disposes.lock().unwrap().clone()
    }

    /// 让之后的 `wait_submission` 全部挂起，直到 [`FakeAgentRuntime::release_waits`] 放行一次。
    ///
    /// 用来制造“运行已经提交、还没有收场”的时点：并发续命的用例必须停在这里才能观察到
    /// 台账上的 `Running` 占位。
    pub fn hold_waits(&self) {
        *self.state.wait_gate.lock().unwrap() = Some(Arc::new(tokio::sync::Semaphore::new(0)));
    }

    /// 放行一次被 [`FakeAgentRuntime::hold_waits`] 挂住的等待。
    pub fn release_waits(&self) {
        if let Some(gate) = self.state.wait_gate.lock().unwrap().as_ref() {
            gate.add_permits(1);
        }
    }

    /// 让之后的 `run_agent` 在受理之前挂起，直到 [`FakeAgentRuntime::release_runs`] 放行一次。
    ///
    /// 配合 [`FakeAgentRuntime::run_entries`] 可以把派生停在"已通过成员台账检查、尚未登记台账"
    /// 的窗口里，用来覆盖台账在窗口内关闭的失败路径。
    pub fn hold_runs(&self) {
        *self.state.run_gate.lock().unwrap() = Some(Arc::new(tokio::sync::Semaphore::new(0)));
    }

    /// 放行一次被 [`FakeAgentRuntime::hold_runs`] 挂住的 `run_agent`。
    pub fn release_runs(&self) {
        if let Some(gate) = self.state.run_gate.lock().unwrap().as_ref() {
            gate.add_permits(1);
        }
    }

    /// 进入 `run_agent` 的次数；被挂住的调用也计入。
    pub fn run_entries(&self) -> usize {
        self.state.run_entries.load(Ordering::SeqCst)
    }

    /// 脚本化：`abort` 先放行全部挂起的等待，再等它们真的收场才返回。
    ///
    /// 真实运行时中断活动 Run 后，提交终态很快交付；用例要复现的正是“监控任务在终止链路
    /// 完成之前就从运行报告醒来”。`abort` 返回前等 `in_flight_waits` 归零，因此监控任务的结算
    /// 一定发生在终止链路的后续步骤（`stop`、终止通知）之前。
    pub fn script_abort_settles_waits(&self) {
        self.state.abort_settles_waits.store(true, Ordering::SeqCst);
    }

    /// 脚本化下一条提交的终态（每次受理时取当时的快照）。
    pub fn script(&self, outcome: SubmissionOutcome) {
        *self.state.next_outcome.lock().unwrap() = outcome;
    }

    /// 脚本化对外状态：团队的唤醒判定读 `status`，用例用它把 leader 摆成空闲或忙。
    ///
    /// 只影响 `agent_state.status`，不影响受理、终态与交互式语义；未脚本化时按空闲返回。
    pub fn script_status(&self, status: VisibilityStatus) {
        *self.state.status.lock().unwrap() = Some(status);
    }

    /// 脚本化快照的交互式语义（`AgentSnapshot.interactive`）。
    ///
    /// 继承型在分叉之前读父会话快照：`false` 表示 headless/SDK/cron 父级，必须拒绝而不是分叉。
    /// 未脚本化时按 `true`（与契约里旧快照的缺省一致）。
    pub fn script_interactive(&self, interactive: bool) {
        *self.state.interactive.lock().unwrap() = Some(interactive);
    }

    /// 让下一次 `status` 返回给定错误；取用后清空，只生效一次。
    ///
    /// 用来覆盖"成员实例已经不在"（`NotFound` / `Disposed`）与真实读失败两条路径：前者应当退回档案
    /// 状态或按不活跃处理，后者应当照实上抛。
    pub fn fail_status(&self, error: AgentError) {
        *self.state.status_error.lock().unwrap() = Some(error);
    }

    /// 脚本化一条成功报告，回复为 `reply`。
    pub fn script_completed(&self, reply: &str) {
        self.script_completed_with(Some(reply), default_usage());
    }

    /// 脚本化一条成功报告，可分别指定回复与用量。
    pub fn script_completed_with(&self, reply: Option<&str>, usage: UsageSummary) {
        self.script(completed_outcome(reply, usage));
    }

    /// 脚本化一条 `CancelledBeforeStart`：尚未进入 Loop 就被取消。
    pub fn script_cancelled_before_start(&self) {
        self.script(SubmissionOutcome::CancelledBeforeStart);
    }

    /// 脚本化一条未执行的提交，由调用方给出原因。
    pub fn script_not_processed(&self, reason: NotProcessedReason) {
        self.script(SubmissionOutcome::NotProcessed(reason));
    }

    /// 脚本化一条带 Loop 终态的已执行报告。
    pub fn script_run_outcome(
        &self,
        outcome: LoopOutcome,
        reply: Option<&str>,
        errors: Vec<LoopError>,
        usage: UsageSummary,
    ) {
        self.script(SubmissionOutcome::Executed(run_report(
            outcome, reply, usage, errors,
        )));
    }

    /// 让下一次 `run_agent` 返回给定错误；取用后清空，只生效一次。
    pub fn fail_run(&self, error: AgentError) {
        *self.state.run_error.lock().unwrap() = Some(error);
    }

    /// 让下一次 `wait_submission` 返回给定错误；取用后清空，只生效一次。
    pub fn fail_wait(&self, error: AgentError) {
        *self.state.wait_error.lock().unwrap() = Some(error);
    }

    /// 让下一次 `abort` 返回给定错误；取用后清空，只生效一次。
    ///
    /// 用来覆盖“认领之后、`stop` 之前失败”的路径：终止没有成立，认领必须回滚，监控台账仍按
    /// 运行报告结算。与 [`FakeAgentRuntime::script_abort_settles_waits`] 一起用时，挂起的运行报告
    /// 会先于错误返回被交付，覆盖“失败的中断撞上抢先的认领结算”这条时序。
    pub fn fail_abort(&self, error: AgentError) {
        *self.state.abort_error.lock().unwrap() = Some(error);
    }

    /// 直接受理一条提交并返回它的标识，不经过 `run_agent`。
    ///
    /// 后台监控台账的用例只关心"等待哪个提交、收到什么报告"，不必为它准备一次完整的派发；
    /// 终态仍取 [`FakeAgentRuntime::script`] 系列设置的下一份脚本。生产路径上提交标识来自
    /// `run_agent` 的回执，这里只是把同一份记录写进去。
    pub fn accept_submission(&self) -> SubmissionId {
        let index = self.state.accepted.fetch_add(1, Ordering::SeqCst);
        let submission_id = SubmissionId::from(format!("submission-{index}"));
        let outcome = self.state.next_outcome.lock().unwrap().clone();
        self.state
            .outcomes
            .lock()
            .unwrap()
            .insert(submission_id.clone(), outcome);
        submission_id
    }
}

impl AgentRuntimeApi for FakeAgentRuntime {
    /// 受理一条输入：先核对实例选项，再按脚本记录终态。
    fn run_agent<'a>(
        &'a self,
        request: RunAgentRequest,
    ) -> futures_util::future::BoxFuture<'a, Result<RunAgentReceipt, AgentError>> {
        Box::pin(async move {
            if let Some(error) = self.state.run_error.lock().unwrap().take() {
                return Err(error);
            }
            self.state.run_entries.fetch_add(1, Ordering::SeqCst);
            let gate = self.state.run_gate.lock().unwrap().clone();
            if let Some(gate) = gate {
                let _permit = gate.acquire().await;
            }
            {
                let mut accepted = self.state.accepted_options.lock().unwrap();
                match accepted.get(&request.agent_options.agent_id) {
                    // 同一实例的选项必须逐字段一致；比较用上游派生出来的整体相等。
                    Some(seen) if *seen != request.agent_options => {
                        return Err(AgentError::AgentOptionsConflict);
                    }
                    Some(_) => {}
                    None => {
                        accepted.insert(
                            request.agent_options.agent_id.clone(),
                            request.agent_options.clone(),
                        );
                    }
                }
            }
            let submission_id = self.accept_submission();
            self.state.requests.lock().unwrap().push(request);
            Ok(RunAgentReceipt {
                submission_id,
                instance_id: Default::default(),
                disposition: RunDisposition::Started {
                    run_id: RunId::default(),
                },
            })
        })
    }

    /// 返回受理时记录的终态；未知提交视为不存在。
    ///
    /// 用例可以用 [`FakeAgentRuntime::hold_waits`] 把这次等待挂住：等待在放行之前不会产生
    /// 报告，从而让“运行已经提交、还没有收场”成为可观察的时点。等待计数在挂起**之前**加一，
    /// 用例因此能确认调用已经到达这里。
    fn wait_submission<'a>(
        &'a self,
        session_id: &'a SessionId,
        submission_id: &'a SubmissionId,
    ) -> futures_util::future::BoxFuture<'a, Result<SubmissionReport, AgentError>> {
        Box::pin(async move {
            self.state.waits.fetch_add(1, Ordering::SeqCst);
            self.state
                .wait_requests
                .lock()
                .unwrap()
                .push((session_id.clone(), submission_id.clone()));
            // 在途计数用守卫表达：future 被丢弃（轮次被取消）时同样减一，用例因此能区分
            // "还在等"与"已经被取消"。
            self.state.in_flight_waits.fetch_add(1, Ordering::SeqCst);
            let _in_flight = InFlightWait(Arc::clone(&self.state.in_flight_waits));
            let gate = self.state.wait_gate.lock().unwrap().clone();
            if let Some(gate) = gate {
                let _permit = gate.acquire().await;
            }
            if let Some(error) = self.state.wait_error.lock().unwrap().take() {
                return Err(error);
            }
            let outcome = self
                .state
                .outcomes
                .lock()
                .unwrap()
                .get(submission_id)
                .cloned()
                .ok_or(AgentError::NotFound)?;
            Ok(SubmissionReport {
                submission_id: submission_id.clone(),
                run_id: Some(RunId::default()),
                outcome,
                abort_requested: false,
                errors: Vec::new(),
            })
        })
    }

    /// 返回对外快照；团队唤醒与继承型分叉前的交互性判定都读它。
    ///
    /// 未脚本化时按空闲、交互式返回：非交互语义（headless/SDK/cron 父级）必须由用例显式
    /// [`FakeAgentRuntime::script_interactive`]，否则继承型会按正常交互式父级继续分叉。
    fn status(&self, _session_id: &SessionId) -> Result<AgentSnapshot, AgentError> {
        if let Some(error) = self.state.status_error.lock().unwrap().take() {
            return Err(error);
        }
        let status = self
            .state
            .status
            .lock()
            .unwrap()
            .unwrap_or(VisibilityStatus::Idle);
        let interactive = self.state.interactive.lock().unwrap().unwrap_or(true);
        Ok(AgentSnapshot {
            identity: Default::default(),
            agent_state: AgentState {
                status,
                loop_status: LoopStatus::Idle,
                agent_status: AgentStatus::Idle,
            },
            interactive,
        })
    }

    /// 同步执行不列实例。
    fn list(&self) -> Result<Vec<AgentSnapshot>, AgentError> {
        unreachable!("sync execution never lists agent instances")
    }

    /// 记录一次中断并返回“已受理”：终止链路要先中断活动 Run，再结算排队输入。
    ///
    /// 脚本化 [`FakeAgentRuntime::script_abort_settles_waits`] 之后，这里还会放行挂起的等待并等
    /// 它们收场——模拟真实运行时“中断即交付终态”，用来复现终止与运行报告的竞态。
    ///
    /// 放行发生在错误检查**之前**：`script_abort_settles_waits` + `fail_abort` 一起用时，运行报告
    /// 会在 `abort` 返回错误之前到达，用例因此能覆盖“失败的中断与抢先的终态结算撞在一起”的时序。
    fn abort<'a>(
        &'a self,
        session_id: &'a SessionId,
    ) -> futures_util::future::BoxFuture<'a, Result<AbortReceipt, AgentError>> {
        Box::pin(async move {
            if self.state.abort_settles_waits.load(Ordering::SeqCst) {
                let gate = self.state.wait_gate.lock().unwrap().clone();
                if let Some(gate) = gate {
                    let pending = self.state.in_flight_waits.load(Ordering::SeqCst);
                    gate.add_permits(pending.max(1));
                }
                while self.state.in_flight_waits.load(Ordering::SeqCst) > 0 {
                    tokio::task::yield_now().await;
                }
            }
            if let Some(error) = self.state.abort_error.lock().unwrap().take() {
                return Err(error);
            }
            if let Some(log) = self.state.log.lock().unwrap().as_ref() {
                log.record("abort");
            }
            self.state.aborts.lock().unwrap().push(session_id.clone());
            Ok(AbortReceipt {
                instance_id: Default::default(),
                run_id: None,
                disposition: AbortDisposition::Accepted,
            })
        })
    }

    /// 记录一次实例释放：终止链路在中断之后调用它结算排队输入。
    fn dispose<'a>(
        &'a self,
        session_id: &'a SessionId,
    ) -> futures_util::future::BoxFuture<'a, Result<(), AgentError>> {
        Box::pin(async move {
            if let Some(log) = self.state.log.lock().unwrap().as_ref() {
                log.record("dispose");
            }
            self.state.disposes.lock().unwrap().push(session_id.clone());
            Ok(())
        })
    }

    /// 同步执行不关闭运行时。
    fn shutdown<'a>(
        &'a self,
        _mode: ShutdownMode,
    ) -> futures_util::future::BoxFuture<'a, Result<(), AgentError>> {
        unreachable!("sync execution never shuts the runtime down")
    }

    /// 受理门禁恒为打开：替身没有关闭流程。
    fn lifecycle(&self) -> RuntimeLifecycle {
        RuntimeLifecycle::Open
    }
}

/// 把运行时替身包装成可以传给执行层的真实服务。
pub fn agent_runtime_service(runtime: FakeAgentRuntime) -> AgentRuntimeService {
    AgentRuntimeService {
        api: Box::new(runtime),
    }
}

/// 内存会话服务：记录每次创建/打开/分叉的参数，返回一个可用的会话句柄。
#[derive(Clone)]
pub struct FakeSession {
    /// 共享状态；克隆只复制这个 `Arc`。
    state: Arc<SessionState>,
}

/// 父会话的当前工作目录：替身默认回答这份目录，子会话因此有确定的继承目标。
const DEFAULT_PARENT_CWD: &str = "/parent-session";

/// 替身的共享状态。
#[derive(Default)]
struct SessionState {
    /// 已创建的会话参数，按创建顺序。
    created: Mutex<Vec<CreateSessionParams>>,
    /// 已被打开的会话标识，按打开顺序；续命必须走这条路径，用例据此断言没重新建会话。
    opened: Mutex<Vec<SessionId>>,
    /// 为真时创建一律返回 `AlreadyExists`。
    already_exists: AtomicBool,
    /// 为真时打开一律返回 `NotFound`：模拟“记录还在、子会话已被删除”。
    open_not_found: AtomicBool,
    /// 已收到的分叉请求（源会话 + 选项），按调用顺序。
    forks: Mutex<Vec<(SessionId, ForkOptions)>>,
    /// 分叉结果的脚本。
    fork_script: Mutex<ForkScript>,
    /// 会话数据目录根；`None` 时 `get_session_data_dir` 炸在调用点：用例必须显式声明落盘位置。
    data_root: Option<PathBuf>,
    /// 父会话的当前工作目录；`None` 时用 [`DEFAULT_PARENT_CWD`]。
    parent_cwd: Mutex<Option<PathBuf>>,
    /// 为真时 `get_session_data_dir` 一律返回 `NotFound`：模拟父会话不存在或未登记。
    data_dir_not_found: AtomicBool,
}

/// 会话分叉替身的脚本。
#[derive(Default)]
enum ForkScript {
    /// 默认：以请求的源会话为父链接，返回固定子会话标识。
    #[default]
    FollowSource,
    /// 用例脚本化的结果（成功或错误）。
    Scripted(Box<Result<ForkOutcome, ForkError>>),
}

impl Default for FakeSession {
    /// 默认允许重复创建、允许打开、分叉成功；只有用例显式脚本化时才返回错误。
    ///
    /// 会话数据目录默认没有根：元数据落盘的用例必须用 [`FakeSession::with_data_root`] 声明。
    fn default() -> Self {
        Self {
            state: Arc::new(SessionState::default()),
        }
    }
}

impl FakeSession {
    /// 构造一个默认允许创建、打开与分叉的替身。
    pub fn new() -> Self {
        Self::default()
    }

    /// 脚本化父会话的当前工作目录：子会话默认继承它。
    pub fn script_parent_cwd(&self, path: impl Into<PathBuf>) {
        *self.state.parent_cwd.lock().unwrap() = Some(path.into());
    }

    /// 父会话的当前工作目录；没有脚本化时是 [`DEFAULT_PARENT_CWD`]。
    fn parent_cwd(&self) -> PathBuf {
        self.state
            .parent_cwd
            .lock()
            .unwrap()
            .clone()
            .unwrap_or_else(|| PathBuf::from(DEFAULT_PARENT_CWD))
    }

    /// 构造一个把会话数据目录回答成 `{data_root}/{session_id}` 的替身。
    ///
    /// 元数据存储层经 `SessionApi::get_session_data_dir` 取父会话目录；用例给出临时根目录后，
    /// 落盘形状与真实宿主一致（`{data_root}/{父会话}/subagents/agent-<id>.meta.json`）。
    pub fn with_data_root(data_root: PathBuf) -> Self {
        Self {
            state: Arc::new(SessionState {
                data_root: Some(data_root),
                ..SessionState::default()
            }),
        }
    }

    /// 按创建顺序返回全部创建参数。
    pub fn created_sessions(&self) -> Vec<CreateSessionParams> {
        self.state.created.lock().unwrap().clone()
    }

    /// 按打开顺序返回被打开过的会话标识。
    pub fn opened_sessions(&self) -> Vec<SessionId> {
        self.state.opened.lock().unwrap().clone()
    }

    /// 脚本化：之后每次创建都返回 [`SessionError::AlreadyExists`]。
    pub fn script_already_exists(&self) {
        self.state.already_exists.store(true, Ordering::SeqCst);
    }

    /// 脚本化：之后每次打开都返回 [`SessionError::NotFound`]。
    pub fn script_open_not_found(&self) {
        self.state.open_not_found.store(true, Ordering::SeqCst);
    }

    /// 脚本化：之后每次 `get_session_data_dir` 都返回 [`SessionError::NotFound`]。
    ///
    /// 真实会话服务只为已登记的会话回答数据目录；默认替身把所有标识都当成已登记。需要验证
    /// “父会话不存在”的用例（恢复路由的 404）用这个方法切到真实服务的口径。
    pub fn script_data_dir_not_found(&self) {
        self.state.data_dir_not_found.store(true, Ordering::SeqCst);
    }

    /// 默认脚本分叉出来的子会话标识。
    pub fn default_child() -> SessionId {
        SessionId::from("forked-session")
    }

    /// 按调用顺序返回分叉请求（源会话 + 选项）。
    ///
    /// 继承型的用例据此断言源会话是调用方会话、`mode` 是 clone、`agent_id` 刻意留空。
    pub fn fork_calls(&self) -> Vec<(SessionId, ForkOptions)> {
        self.state.forks.lock().unwrap().clone()
    }

    /// 脚本化下一次分叉的结果；只影响之后的调用。
    pub fn script_fork_result(&self, outcome: Result<ForkOutcome, ForkError>) {
        *self.state.fork_script.lock().unwrap() = ForkScript::Scripted(Box::new(outcome));
    }
}

impl SessionApi for FakeSession {
    /// 记录参数并返回句柄；脚本化时改为返回 `AlreadyExists`。
    fn create_session(
        &self,
        params: CreateSessionParams,
    ) -> BoxFuture<'_, Result<SessionHandle, SessionError>> {
        Box::pin(async move {
            if self.state.already_exists.load(Ordering::SeqCst) {
                return Err(SessionError::AlreadyExists);
            }
            let session_id = params.session_id.clone().unwrap_or_default();
            let parent_session_id = params.parent_session_id.clone();
            let cwd = params.cwd.clone().unwrap_or_default();
            self.state.created.lock().unwrap().push(params);
            Ok(SessionHandle {
                context: SessionContext {
                    session_id,
                    workspace: SessionDirectory {
                        id: None,
                        cwd: Some(cwd.clone()),
                    },
                    original_cwd: cwd.clone(),
                    session_cwd: cwd.clone(),
                    session_project_dir: cwd,
                    parent_session_id,
                },
                generation: 1,
            })
        })
    }

    /// 记录被打开的会话并返回句柄；脚本化时改为返回 `NotFound`。
    ///
    /// 续命走这条路径：成功打开说明“子会话还在”，因此用例可以用它断言续命没有重走建会话。
    fn open_session<'a>(
        &'a self,
        session_id: &'a SessionId,
        _cwd: Option<std::path::PathBuf>,
        _parent_session_id: Option<&'a SessionId>,
    ) -> BoxFuture<'a, Result<SessionHandle, SessionError>> {
        Box::pin(async move {
            self.state.opened.lock().unwrap().push(session_id.clone());
            if self.state.open_not_found.load(Ordering::SeqCst) {
                return Err(SessionError::NotFound);
            }
            Ok(SessionHandle {
                context: SessionContext {
                    session_id: session_id.clone(),
                    workspace: SessionDirectory {
                        id: None,
                        cwd: Some(std::path::PathBuf::new()),
                    },
                    original_cwd: std::path::PathBuf::new(),
                    session_cwd: std::path::PathBuf::new(),
                    session_project_dir: std::path::PathBuf::new(),
                    parent_session_id: None,
                },
                generation: 1,
            })
        })
    }

    /// 回答父会话的当前工作目录：子会话建会话时据此继承目录（问题 #92）。
    fn get_cwd(&self, _session_id: &SessionId) -> Result<std::path::PathBuf, SessionError> {
        Ok(self.parent_cwd())
    }

    /// 回答 `{data_root}/{session_id}`；用例没有声明根目录时炸在调用点。
    ///
    /// 默认把所有标识都当成已登记（真实实现只为已登记的会话回答目录）；脚本化
    /// [`FakeSession::script_data_dir_not_found`] 之后一律返回 `NotFound`。
    fn get_session_data_dir(&self, session_id: &SessionId) -> Result<PathBuf, SessionError> {
        if self.state.data_dir_not_found.load(Ordering::SeqCst) {
            return Err(SessionError::NotFound);
        }
        let root = self
            .state
            .data_root
            .as_ref()
            .expect("the fake session answers data directories only when a root is scripted");
        Ok(root.join(session_id.as_str()))
    }

    /// 同步执行不改工作目录。
    fn change_cwd(
        &self,
        _session_id: &SessionId,
        _target_dir: std::path::PathBuf,
    ) -> Result<std::path::PathBuf, SessionError> {
        unreachable!("sync execution never changes the working directory")
    }

    /// 同步执行不关闭子会话：会话随父会话生命周期管理。
    fn close_session<'a>(
        &'a self,
        _session_id: &'a SessionId,
        _reason: Option<SessionCloseReason>,
    ) -> BoxFuture<'a, Result<CloseReport, SessionError>> {
        unreachable!("sync execution never closes the child session")
    }

    /// 同步执行不删除会话。
    fn delete_session<'a>(
        &'a self,
        _session_id: &'a SessionId,
    ) -> BoxFuture<'a, Result<(), SessionError>> {
        unreachable!("sync execution never deletes a session")
    }

    /// 同步执行不列会话。
    fn list_sessions(
        &self,
        _params: ListSessionsParams,
    ) -> BoxFuture<'_, Result<Vec<SessionResponse>, SessionError>> {
        unreachable!("sync execution never lists sessions")
    }

    /// 同步执行不读会话详情。
    fn get_session<'a>(
        &'a self,
        _session_id: &'a SessionId,
    ) -> BoxFuture<'a, Result<SessionResponse, SessionError>> {
        unreachable!("sync execution never reads session details")
    }

    /// 同步执行不做会话检索。
    fn agentic_session_search<'a>(
        &'a self,
        _query: &'a str,
        _logs: &'a [SessionLogEntry],
        _signal: Option<core_contracts::CancellationToken>,
    ) -> BoxFuture<'a, Result<Vec<SessionLogEntry>, SessionError>> {
        unreachable!("sync execution never searches sessions")
    }

    /// 同步执行不判定跨项目恢复。
    fn check_cross_project_resume(
        &self,
        _session_id: &SessionId,
        _new_cwd: &std::path::Path,
    ) -> Result<CrossProjectResumeResult, SessionError> {
        unreachable!("sync execution never checks cross-project resume")
    }

    /// 同步执行不导出会话。
    fn export_session<'a>(
        &'a self,
        _session_id: &'a SessionId,
        _filename: Option<&'a str>,
    ) -> BoxFuture<'a, Result<ExportResponse, SessionError>> {
        unreachable!("sync execution never exports a session")
    }

    /// 同步执行不读消息视图：回复来自运行时报告。
    fn get_session_messages(
        &self,
        _session_id: &SessionId,
        _revision: Option<&MessageRevision>,
    ) -> Result<MessageView, SessionError> {
        unreachable!("sync execution never reads the message view")
    }

    /// 同步执行不追加消息：子会话的转录由 Loop 写。
    fn append_message<'a>(
        &'a self,
        _session_id: &'a SessionId,
        _message: Message,
        _expected_revision: Option<MessageRevision>,
    ) -> BoxFuture<
        'a,
        Result<context_management_contracts::transcript::AppendReceipt, AppendMessageError>,
    > {
        unreachable!("sync execution never appends session messages")
    }

    /// 同步执行不替换消息。
    fn replace_message<'a>(
        &'a self,
        _session_id: &'a SessionId,
        _range: MessageRange,
        _messages: Vec<Message>,
        _expected_revision: Option<MessageRevision>,
    ) -> BoxFuture<
        'a,
        Result<context_management_contracts::transcript::AppendReceipt, ReplaceMessageError>,
    > {
        unreachable!("sync execution never replaces session messages")
    }

    /// 同步执行不插入消息。
    fn insert_message<'a>(
        &'a self,
        _session_id: &'a SessionId,
        _before_message_id: Option<MessageId>,
        _messages: Vec<Message>,
        _expected_revision: Option<MessageRevision>,
    ) -> BoxFuture<
        'a,
        Result<context_management_contracts::transcript::AppendReceipt, InsertMessageError>,
    > {
        unreachable!("sync execution never inserts session messages")
    }

    /// 同步执行不删除消息。
    fn delete_message<'a>(
        &'a self,
        _session_id: &'a SessionId,
        _range: MessageRange,
        _expected_revision: Option<MessageRevision>,
    ) -> BoxFuture<
        'a,
        Result<context_management_contracts::transcript::AppendReceipt, DeleteMessageError>,
    > {
        unreachable!("sync execution never deletes session messages")
    }

    /// 同步执行不回退消息。
    fn rewind_message<'a>(
        &'a self,
        _session_id: &'a SessionId,
        _message_id: MessageId,
        _expected_revision: Option<MessageRevision>,
    ) -> BoxFuture<
        'a,
        Result<context_management_contracts::transcript::AppendReceipt, RewindMessageError>,
    > {
        unreachable!("sync execution never rewinds session messages")
    }

    /// 同步执行不重置消息。
    fn reset_messages<'a>(
        &'a self,
        _session_id: &'a SessionId,
    ) -> BoxFuture<'a, Result<SessionInfo, ResetMessagesError>> {
        unreachable!("sync execution never resets session messages")
    }

    /// 记录分叉请求（源会话 + 选项）并返回脚本化结果。
    ///
    /// 默认脚本以**请求的源会话**为父链接：正是继承型要求的形状。脚本化成错误时原样返回，
    /// 用例据此覆盖能力缺席（`Unsupported`）与持久化失败（`Persistence`）两条映射。
    fn fork_session<'a>(
        &'a self,
        session_id: &'a SessionId,
        options: ForkOptions,
    ) -> BoxFuture<'a, Result<ForkOutcome, ForkError>> {
        Box::pin(async move {
            self.state
                .forks
                .lock()
                .unwrap()
                .push((session_id.clone(), options.clone()));
            let script = self.state.fork_script.lock().unwrap();
            match &*script {
                ForkScript::FollowSource => Ok(ForkOutcome {
                    session_id: Self::default_child(),
                    mode: options.mode,
                    path: Some(std::path::PathBuf::from("forked-session.jsonl")),
                    parent_session_id: session_id.clone(),
                    copied_records: 3,
                }),
                ForkScript::Scripted(result) => (**result).clone(),
            }
        })
    }
}

/// 把会话替身包装成可以传给执行层的真实服务。
pub fn session_service(session: FakeSession) -> SessionService {
    SessionService {
        api: Box::new(session),
    }
}

/// 内存子代理目录：一张小的定义表，未命中按契约返回 `NotFound`。
#[derive(Clone)]
pub struct FakeCatalog {
    /// 按名称索引的定义表。
    definitions: BTreeMap<String, AgentDefinition>,
}

impl Default for FakeCatalog {
    /// 默认表只有具名定义 `reviewer`，足以覆盖“具名优先于通用”的解析路径。
    fn default() -> Self {
        Self {
            definitions: BTreeMap::from([("reviewer".to_owned(), reviewer_definition())]),
        }
    }
}

impl FakeCatalog {
    /// 构造一张只有默认定义表的目录。
    pub fn new() -> Self {
        Self::default()
    }

    /// 用给定的定义表构造目录。
    pub fn from_definitions(definitions: Vec<AgentDefinition>) -> Self {
        Self {
            definitions: definitions
                .into_iter()
                .map(|definition| (definition.name.clone(), definition))
                .collect(),
        }
    }
}

impl SubagentCatalogBackend for FakeCatalog {
    /// 全部定义，按名称排序。
    fn list(&self) -> Result<Vec<AgentDefinition>, AgentCatalogError> {
        Ok(self.definitions.values().cloned().collect())
    }

    /// 按名称查找；未命中返回 `NotFound`。
    fn get(&self, name: &str) -> Result<AgentDefinition, AgentCatalogError> {
        self.definitions
            .get(name)
            .cloned()
            .ok_or_else(|| AgentCatalogError::NotFound(name.to_owned()))
    }

    /// 目录替身不写定义。
    fn create(
        &self,
        _source: AgentSource,
        _name: &str,
        _fields: &AgentFields,
    ) -> Result<AgentDefinition, AgentCatalogError> {
        Err(AgentCatalogError::Unsupported(
            "the fake catalogue is read-only".to_owned(),
        ))
    }

    /// 目录替身不改定义。
    fn update(
        &self,
        _source: AgentSource,
        _name: &str,
        _fields: &AgentFields,
    ) -> Result<AgentDefinition, AgentCatalogError> {
        Err(AgentCatalogError::Unsupported(
            "the fake catalogue is read-only".to_owned(),
        ))
    }

    /// 目录替身不删定义。
    fn remove(
        &self,
        _source: AgentSource,
        _name: &str,
    ) -> Result<AgentDefinition, AgentCatalogError> {
        Err(AgentCatalogError::Unsupported(
            "the fake catalogue is read-only".to_owned(),
        ))
    }

    /// 不接入外部来源：编号恒为 0。
    fn register_provider(&self, _provider: Arc<dyn AgentProvider>) -> AgentProviderId {
        0
    }

    /// 没有可注销的来源。
    fn unregister_provider(&self, _id: AgentProviderId) {}
}

/// 把目录替身包装成定义层与派发层共用的真实服务。
pub fn catalogue_service(catalog: FakeCatalog) -> SubagentCatalogService {
    SubagentCatalogService::new(catalog)
}

/// 默认具名定义：带工具约束、模型、权限模式与轮次上限，便于断言字段翻译。
pub fn reviewer_definition() -> AgentDefinition {
    AgentDefinition {
        name: "reviewer".to_owned(),
        description: "Reviews changes".to_owned(),
        source: AgentSource::Project,
        path: String::new(),
        system_prompt: "You review changes.".to_owned(),
        config: AgentConfig {
            tools: Some(vec!["Read".to_owned()]),
            disallowed_tools: vec!["Bash".to_owned()],
            model: Some("main/model-x".to_owned()),
            permission_mode: Some(AgentPermissionMode::AcceptEdits),
            max_turns: Some(7),
            ..AgentConfig::default()
        },
    }
}

/// 默认用量：一次模型请求、两条工具调用。
pub fn default_usage() -> UsageSummary {
    UsageSummary {
        model_requests: 1,
        prompt_tokens: 10,
        completion_tokens: 5,
        tool_calls: 2,
    }
}

/// 构造一条 `Completed` 的已执行终态。
fn completed_outcome(reply: Option<&str>, usage: UsageSummary) -> SubmissionOutcome {
    SubmissionOutcome::Executed(run_report(LoopOutcome::Completed, reply, usage, Vec::new()))
}

/// 构造一份已执行的运行报告；身份字段用缺省值，投影只读终态、正文、用量与错误。
pub fn run_report(
    outcome: LoopOutcome,
    reply: Option<&str>,
    usage: UsageSummary,
    errors: Vec<LoopError>,
) -> RunReport {
    RunReport {
        run_id: RunId::default(),
        outcome,
        reply: reply.map(str::to_owned),
        stop_reason: None,
        turn_count: 0,
        usage,
        // 投影不读首条消息标识；这里没有会话消息可对应。
        first_message_id: None,
        safe_exit: false,
        errors,
    }
}

/// 替身分配的任务编号：固定值，用例直接按它断言结果里的 `task_id`。
pub const FAKE_TASK_ID: &str = "task-1";

/// 替身给出的输出位置：相对路径，用例不该依赖本机的绝对路径。
const FAKE_OUTPUT_PATH: &str = "task-1.out";

/// 内存任务运行时：记录登记、结算与终止，并按脚本回答可用性。
///
/// 默认可用（[`FakeTaskRuntime::available`]）；[`FakeTaskRuntime::disabled`] 模拟任务注册表缺席
/// 的宿主，此时 `is_available` 与 `register` 都按“不可用”回答。
/// [`FakeTaskRuntime::script_register_unavailable`] 与
/// [`FakeTaskRuntime::script_receipt_without_output`] 模拟另外两种故障：`is_available` 说可用，
/// 某个具体调用点才反悔——执行层不得据此回退降级，只能按任务侧真实失败报出。
///
/// 登记回执的输出位置有两种脚本：默认带固定路径，脚本化成“没有输出文件”时是 `None`。
///
/// `progress` 只记录、不做脚本：进度上报由进度上报表经 Cordis 事件驱动（`subagent/progress.rs`），
/// 用例用 [`FakeTaskRuntime::progress_reports`] 核对"哪一轮、最近一次工具"是否原样到达端口。
#[derive(Clone)]
pub struct FakeTaskRuntime {
    /// 共享状态；克隆只复制这个 `Arc`。
    state: Arc<TaskRuntimeState>,
}

/// 替身的共享状态。
struct TaskRuntimeState {
    /// 当前是否可用。
    available: AtomicBool,
    /// 置位后 `register` 返回 `Unavailable`，而 `is_available` 仍为真：模拟端口先报可用、
    /// 登记时才反悔。
    register_refuses: AtomicBool,
    /// 置位后**下一次** `register` 返回 `InvalidInput`（同 id 在册未终态），随后自动撤销：
    /// 模拟任务登记簿在“上一轮结算在途”窗口里的拒绝。
    register_conflicts: AtomicBool,
    /// 置位后登记回执不带输出位置，而 `is_available` 与 `register` 都正常：模拟“任务登记成功、
    /// 但没有输出文件”。
    receipt_without_output: AtomicBool,
    /// `register` 被调用的次数（含被拒），用来断言“只尝试了一次”。
    register_attempts: AtomicUsize,
    /// 已受理的登记，按登记顺序。
    registrations: Mutex<Vec<TaskRegistration>>,
    /// 每次登记是否带取消钩子，与 `registrations` 同序：用来断言“这次任务能不能被通用取消停止”。
    cancellable: Mutex<Vec<bool>>,
    /// 已结算的终态，按结算顺序。
    finishes: Mutex<Vec<(TaskHandle, TaskTerminalResult)>>,
    /// 已上报的进度，按上报顺序。
    progress: Mutex<Vec<(TaskHandle, TaskProgress)>>,
    /// 已请求终止的调用，按请求顺序。
    stops: Mutex<Vec<(TaskId, CancelOrigin)>>,
    /// 脚本化的 `finish` 返回值；`None` 时返回本次请求的终态。
    ///
    /// 端口文档说明适配器可能返回"请求的状态"，而登记簿里的实际记录在并发 `stop` 抢先时是
    /// 另一回事。台账必须按运行报告决定终态，不能把这个返回值当事实；用例把它摆成与请求不同的
    /// 值来钉住这一点。
    finish_status: Mutex<Option<TaskStatus>>,
    /// 可选的跨替身调用顺序记录：终止链路用 `stop` 事件断言它排在运行时调用之后。
    log: Mutex<Option<CallLog>>,
}

impl Default for FakeTaskRuntime {
    /// 默认可用、`register` 正常受理。
    fn default() -> Self {
        Self::available()
    }
}

impl FakeTaskRuntime {
    /// 构造一个可用的任务运行时。
    pub fn available() -> Self {
        Self {
            state: Arc::new(TaskRuntimeState {
                available: AtomicBool::new(true),
                register_refuses: AtomicBool::new(false),
                register_conflicts: AtomicBool::new(false),
                receipt_without_output: AtomicBool::new(false),
                register_attempts: AtomicUsize::new(0),
                registrations: Mutex::new(Vec::new()),
                cancellable: Mutex::new(Vec::new()),
                finishes: Mutex::new(Vec::new()),
                progress: Mutex::new(Vec::new()),
                stops: Mutex::new(Vec::new()),
                finish_status: Mutex::new(None),
                log: Mutex::new(None),
            }),
        }
    }

    /// 构造一个不可用的任务运行时：任务插件缺席的宿主。
    pub fn disabled() -> Self {
        let runtime = Self::available();
        runtime.state.available.store(false, Ordering::SeqCst);
        runtime
    }

    /// 脚本化：`is_available` 继续为真，但 `register` 返回 [`TaskError::Unavailable`]。
    pub fn script_register_unavailable(&self) {
        self.state.register_refuses.store(true, Ordering::SeqCst);
    }

    /// 脚本化：`is_available` 与 `register` 都正常，但登记回执不带输出位置
    /// （`TaskRegistrationReceipt::output == None`）。
    pub fn script_receipt_without_output(&self) {
        self.state
            .receipt_without_output
            .store(true, Ordering::SeqCst);
    }

    /// 脚本化：下一次 `register` 按“同 id 在册未终态”拒绝一次（`InvalidInput`），之后照常。
    ///
    /// 用来复现“台账已终态、任务结算在途”的微窗口：恢复层的唤醒登记会撞上一次拒绝并重试。
    pub fn script_register_conflict_next(&self) {
        self.state.register_conflicts.store(true, Ordering::SeqCst);
    }

    /// 把一份跨替身调用记录挂到本替身上：之后的 `stop` 各记一条事件。
    pub fn attach_log(&self, log: CallLog) {
        *self.state.log.lock().unwrap() = Some(log);
    }

    /// 脚本化 `finish` 的返回值（不改它记录的终态）。
    ///
    /// 台账按运行报告决定终态，不能把 `finish` 的返回值当事实；用例把返回值摆成与请求不同的
    /// 值时，这条脚本让"台账没有读返回值"成为可观察的事实。
    pub fn script_finish_status(&self, status: TaskStatus) {
        *self.state.finish_status.lock().unwrap() = Some(status);
    }

    /// 按登记顺序返回全部登记上下文。
    pub fn registrations(&self) -> Vec<TaskRegistration> {
        self.state.registrations.lock().unwrap().clone()
    }

    /// 已受理登记是否带取消钩子（与 [`FakeTaskRuntime::registrations`] 同序）。
    pub fn cancellable(&self) -> Vec<bool> {
        self.state.cancellable.lock().unwrap().clone()
    }

    /// `register` 被调用的次数，含被拒的尝试。
    ///
    /// 与 [`FakeTaskRuntime::register_count`] 的区别：「尝试」说明执行层有没有把请求发出去，
    /// 「受理」说明端口有没有接受。
    pub fn register_attempts(&self) -> usize {
        self.state.register_attempts.load(Ordering::SeqCst)
    }

    /// `register` 实际受理的次数。
    pub fn register_count(&self) -> usize {
        self.state.registrations.lock().unwrap().len()
    }

    /// 按结算顺序返回全部终态结算。
    pub fn finishes(&self) -> Vec<(TaskHandle, TaskTerminalResult)> {
        self.state.finishes.lock().unwrap().clone()
    }

    /// 按请求顺序返回全部终止请求。
    pub fn stop_calls(&self) -> Vec<(TaskId, CancelOrigin)> {
        self.state.stops.lock().unwrap().clone()
    }

    /// 按上报顺序返回全部进度上报。
    pub fn progress_reports(&self) -> Vec<(TaskHandle, TaskProgress)> {
        self.state.progress.lock().unwrap().clone()
    }
}

impl TaskRuntimePort for FakeTaskRuntime {
    /// 按构造时的脚本回答；被脚本化成“登记时反悔”也仍报告可用。
    fn is_available(&self) -> bool {
        self.state.available.load(Ordering::SeqCst)
    }

    /// 记录登记上下文并返回带输出位置的回执；不可用时按 `Unavailable` 拒绝。
    ///
    /// 取消钩子只记录“这次登记可不可以被通用取消接口停止”，不在这里调用。
    fn register(
        &self,
        registration: TaskRegistration,
        cancel: Option<CancelHook>,
    ) -> Result<TaskRegistrationReceipt, TaskError> {
        self.state.register_attempts.fetch_add(1, Ordering::SeqCst);
        if !self.is_available() || self.state.register_refuses.load(Ordering::SeqCst) {
            return Err(TaskError::Unavailable);
        }
        // 一次性冲突脚本：按“同 id 在册未终态”拒绝一次，随后自动撤销。
        if self.state.register_conflicts.swap(false, Ordering::SeqCst) {
            return Err(TaskError::InvalidInput {
                detail: "the explicit task id is still registered as running".to_owned(),
            });
        }
        // 生产方指定的编号要沿用：真实登记簿按它登记（同 id 重开也是这一语义），替身必须一致。
        let requested = registration.task_id.clone();
        self.state.registrations.lock().unwrap().push(registration);
        self.state
            .cancellable
            .lock()
            .unwrap()
            .push(cancel.is_some());
        let output = if self.state.receipt_without_output.load(Ordering::SeqCst) {
            None
        } else {
            Some(OutputRef {
                path: PathBuf::from(FAKE_OUTPUT_PATH),
            })
        };
        Ok(TaskRegistrationReceipt {
            // 生产方指定的编号沿用该编号（与真实登记簿一致）；自动分配时才用替身的固定编号。
            handle: TaskHandle {
                task_id: requested.unwrap_or_else(|| TaskId::new(FAKE_TASK_ID)),
            },
            output,
        })
    }

    /// 记录一次进度上报；登记簿的上报没有返回值，任务因此仍在运行。
    fn progress(
        &self,
        handle: &TaskHandle,
        progress: TaskProgress,
    ) -> Result<TaskStatus, TaskError> {
        self.state
            .progress
            .lock()
            .unwrap()
            .push((handle.clone(), progress));
        Ok(TaskStatus::Running)
    }

    /// 记录结算并返回对应终态（可用 [`FakeTaskRuntime::script_finish_status`] 脚本化返回值）。
    fn finish(
        &self,
        handle: &TaskHandle,
        result: TaskTerminalResult,
    ) -> Result<TaskStatus, TaskError> {
        let status = match result.status {
            TaskTerminalStatus::Completed => TaskStatus::Completed,
            TaskTerminalStatus::Failed => TaskStatus::Failed,
        };
        self.state
            .finishes
            .lock()
            .unwrap()
            .push((handle.clone(), result));
        Ok(self
            .state
            .finish_status
            .lock()
            .unwrap()
            .clone()
            .unwrap_or(status))
    }

    /// 记录一次终止请求并返回 `Stopped`。
    fn stop(&self, task_id: &TaskId, origin: CancelOrigin) -> Result<TaskStatus, TaskError> {
        if let Some(log) = self.state.log.lock().unwrap().as_ref() {
            log.record("stop");
        }
        self.state
            .stops
            .lock()
            .unwrap()
            .push((task_id.clone(), origin));
        Ok(TaskStatus::Stopped)
    }
}

// ---------------------------------------------------------------------------
// 团队持久化的替身：磁盘文件系统、内存 JSONL、会话元数据
// ---------------------------------------------------------------------------

/// 直连磁盘的文件系统替身：在真实临时目录上实现契约语义。
///
/// 团队档案与消息箱都需要**真的**目录与**真的**字节才能验证"损坏的档案保持字节不变"、
/// "目录按需创建"与"分片按文件名枚举"，而真实的 fs 插件只能经 Cordis 上下文装配（本 crate 的
/// 测试不依赖 `cordis-rs`）。因此这里直连磁盘实现 [`FileStore`]：
///
/// - 版本号是 `写代数:字节数`：写代数只在经过本替身写入时递增，因此同一路径的两次写入版本不同；
///   测试直接改文件时退化为字节数，两次长度相同的直接写入不可区分（替身的已知边界，本批用例
///   不依赖它）。
/// - 只实现本批用到的 `resolve`/`stat`/`read_text`/`write_text`/`list_dir`/`delete_file`；
///   其余契约方法一律 `unreachable!`，执行层多调一个契约外的操作就会立刻炸在调用点。
#[derive(Clone)]
pub struct DiskFileStore {
    /// 共享状态；克隆只复制这个 `Arc`。
    state: Arc<DiskState>,
}

/// 替身的共享状态。
struct DiskState {
    /// 每个路径的写代数。
    generations: Mutex<BTreeMap<PathBuf, u64>>,
    /// 下一次 `write_text` 要返回的错误码；取用后清空。
    fail_write: Mutex<Option<FsErrorCode>>,
    /// 为真时之后每次 `write_text` 都返回这里的错误码：模拟持续写失败（收敛失败路径）。
    fail_write_always: Mutex<Option<FsErrorCode>>,
    /// 下一次 `list_dir` 要返回的错误码；取用后清空。
    fail_list_dir: Mutex<Option<FsErrorCode>>,
    /// 为真时，下一次 `write_text` 在版本比较之前先递增写代数，模拟外部并发写；取用后清空。
    bump_before_replace: Mutex<bool>,
    /// `write_text` 的调用次数（含被拒与失败的尝试）。
    writes: AtomicUsize,
}

impl Default for DiskFileStore {
    /// 默认不脚本化任何失败。
    fn default() -> Self {
        Self {
            state: Arc::new(DiskState {
                generations: Mutex::new(BTreeMap::new()),
                fail_write: Mutex::new(None),
                fail_write_always: Mutex::new(None),
                fail_list_dir: Mutex::new(None),
                bump_before_replace: Mutex::new(false),
                writes: AtomicUsize::new(0),
            }),
        }
    }
}

impl DiskFileStore {
    /// 构造一个不脚本化失败的替身。
    pub fn new() -> Self {
        Self::default()
    }

    /// 脚本化：下一次 `write_text` 直接返回 `code`；只生效一次。
    pub fn fail_next_write(&self, code: FsErrorCode) {
        *self.state.fail_write.lock().unwrap() = Some(code);
    }

    /// 脚本化：之后每次 `write_text` 都返回 `code`（持久失败，用于收敛失败路径）；`None` 清除。
    pub fn fail_writes(&self, code: FsErrorCode) {
        *self.state.fail_write_always.lock().unwrap() = Some(code);
    }

    /// 清除持久写失败脚本，让之后的写入恢复正常。
    pub fn clear_writes(&self) {
        *self.state.fail_write_always.lock().unwrap() = None;
    }

    /// 脚本化：下一次 `list_dir` 直接返回 `code`；只生效一次。
    ///
    /// 用来走通"目录本身读不出来"的分支：真实宿主里它是权限或 I/O 故障，替身里用错误码表达。
    pub fn fail_next_list_dir(&self, code: FsErrorCode) {
        *self.state.fail_list_dir.lock().unwrap() = Some(code);
    }

    /// 脚本化：下一次 `write_text` 在版本比较之前先让目标"被外部写过"；只生效一次。
    ///
    /// 用来走通"读与写之间有别的写者"这条竞态路径——档案层应当重读、合并后重试一次。
    pub fn bump_before_replace(&self) {
        *self.state.bump_before_replace.lock().unwrap() = true;
    }

    /// `write_text` 被调用的次数，含被拒与失败的尝试。
    pub fn write_calls(&self) -> usize {
        self.state.writes.load(Ordering::SeqCst)
    }

    /// 观察一个路径的版本；不存在返回 `None`。
    fn version_of(&self, path: &Path) -> Result<Option<FsVersion>, FsError> {
        let metadata = match std::fs::metadata(path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(io_error(error)),
        };
        let generation = self
            .state
            .generations
            .lock()
            .unwrap()
            .get(path)
            .copied()
            .unwrap_or(0);
        Ok(Some(FsVersion::new(format!(
            "{generation}:{}",
            metadata.len()
        ))))
    }

    /// 递增一个路径的写代数。
    fn bump_generation(&self, path: &Path) {
        let mut generations = self.state.generations.lock().unwrap();
        let generation = generations.entry(path.to_path_buf()).or_insert(0);
        *generation = generation.saturating_add(1);
    }
}

/// 把 `io::Error` 压成契约错误；文案固定，不带路径。
fn io_error(error: std::io::Error) -> FsError {
    FsError::with_cause(
        FsErrorCode::IoError,
        "the fake filesystem could not complete the operation",
        error,
    )
}

/// 每次磁盘操作之前让出一次执行权。
///
/// 真实 provider 的每次磁盘操作都是异步 I/O；替身是同步的，如果不让出，`#[tokio::test]` 的
/// current_thread 运行时会把"两个成员的结算"整段串行跑完——版本冲突永远不会发生，并发用例因此
/// 会变成假绿（不做写后确认的写法也能通过）。让出点放在替身里而不是某个用例里：并发窗口是这一层
/// 替身的属性，任何用例都该看到同样的交错。
async fn yield_to_peers() {
    tokio::task::yield_now().await;
}

impl FileStore for DiskFileStore {
    /// 替身没有进程边界：直接用规范化后的路径。
    fn process_path(&self, target: &FsTarget) -> PathBuf {
        target.key().as_path().to_owned()
    }

    /// 绝对路径原样返回：替身不做宿主路径映射。
    fn process_path_from_host_path(&self, host_path: &Path) -> Option<PathBuf> {
        host_path.is_absolute().then(|| host_path.to_owned())
    }

    /// 由路径构造 `file:` URL。
    fn file_url(&self, target: &FsTarget) -> Result<Url, FsError> {
        Url::from_file_path(self.process_path(target))
            .map_err(|()| FsError::new(FsErrorCode::IoError, "invalid file URL"))
    }

    /// 按前缀判断包含关系。
    fn contains(&self, parent: &FsTarget, child: &FsTarget) -> bool {
        child.key().as_path().starts_with(parent.key().as_path())
    }

    /// 团队持久化不检查路径条目本身。
    fn lstat<'a>(
        &'a self,
        _path: &'a Path,
        _cwd: Option<&'a Path>,
        _signal: &'a CancellationToken,
    ) -> FsFuture<'a, Option<FsPathStat>> {
        unreachable!("team persistence never inspects path entries")
    }

    /// 列出直接子项，按名字排序；目录不存在时按契约报 `NotFound`。可脚本化一次失败。
    fn list_dir<'a>(
        &'a self,
        target: &'a FsTarget,
        signal: &'a CancellationToken,
    ) -> FsFuture<'a, Vec<FsDirEntry>> {
        Box::pin(async move {
            yield_to_peers().await;
            if signal.is_cancelled() {
                return Err(FsError::new(FsErrorCode::Aborted, "cancelled"));
            }
            if let Some(code) = self.state.fail_list_dir.lock().unwrap().take() {
                return Err(FsError::new(
                    code,
                    "the fake filesystem was scripted to fail this listing",
                ));
            }
            let directory = self.process_path(target);
            let reader = match std::fs::read_dir(&directory) {
                Ok(reader) => reader,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    return Err(FsError::new(
                        FsErrorCode::NotFound,
                        "the directory does not exist",
                    ));
                }
                Err(error) => return Err(io_error(error)),
            };
            let mut entries = Vec::new();
            for entry in reader {
                let entry = entry.map_err(io_error)?;
                let path = entry.path();
                let metadata = entry.metadata().map_err(io_error)?;
                let kind = if metadata.is_dir() {
                    FsEntryType::Directory
                } else if metadata.is_file() {
                    FsEntryType::File
                } else {
                    FsEntryType::Other
                };
                let version = self.version_of(&path)?;
                entries.push(FsDirEntry {
                    name: entry.file_name(),
                    kind,
                    target: FsTarget::new(FsTargetKey::new(path.clone()), path),
                    version,
                    size: metadata.is_file().then_some(metadata.len()),
                });
            }
            entries.sort_by(|left, right| left.name.cmp(&right.name));
            Ok(entries)
        })
    }

    /// 团队持久化不流式读文件。
    fn stream_text<'a>(
        &'a self,
        _target: &'a FsTarget,
        _signal: &'a CancellationToken,
    ) -> FsFuture<'a, FsTextStream> {
        unreachable!("team persistence never streams text")
    }

    /// 团队持久化不按字节窗口读文件。
    fn read_byte_range<'a>(
        &'a self,
        _target: &'a FsTarget,
        _offset: u64,
        _length: u64,
        _signal: &'a CancellationToken,
    ) -> FsFuture<'a, Vec<u8>> {
        unreachable!("team persistence never reads byte ranges")
    }

    /// 团队持久化不按字面量编辑文件。
    fn edit_text<'a>(
        &'a self,
        _target: &'a FsTarget,
        _edit: &'a FsEditRequest,
        _guard: FsMutationGuard,
        _signal: &'a CancellationToken,
    ) -> FsFuture<'a, FsEditOutcome> {
        unreachable!("team persistence never edits text in place")
    }

    /// 团队持久化不打补丁。
    fn patch_text<'a>(
        &'a self,
        _target: &'a FsTarget,
        _hunks: &'a [FsPatchHunk],
        _guard: FsMutationGuard,
        _signal: &'a CancellationToken,
    ) -> FsFuture<'a, FsEditOutcome> {
        unreachable!("team persistence never patches text")
    }

    /// 删除一个普通文件；已经不存在时报 `NotFound`（调用方先用 `stat` 判定）。
    fn delete_file<'a>(
        &'a self,
        target: &'a FsTarget,
        _guard: FsMutationGuard,
        signal: &'a CancellationToken,
    ) -> FsFuture<'a, FsDeleteOutcome> {
        Box::pin(async move {
            yield_to_peers().await;
            if signal.is_cancelled() {
                return Err(FsError::new(FsErrorCode::Aborted, "cancelled"));
            }
            let path = self.process_path(target);
            std::fs::remove_file(&path).map_err(|error| {
                if error.kind() == std::io::ErrorKind::NotFound {
                    FsError::new(FsErrorCode::NotFound, "the file does not exist")
                } else {
                    io_error(error)
                }
            })?;
            self.state.generations.lock().unwrap().remove(&path);
            Ok(FsDeleteOutcome { before: None })
        })
    }

    /// 团队持久化不移动文件。
    fn move_file<'a>(
        &'a self,
        _src: &'a FsTarget,
        _dst: &'a FsTarget,
        _options: &'a FsMoveOptions,
        _signal: &'a CancellationToken,
    ) -> FsFuture<'a, FsMoveOutcome> {
        unreachable!("team persistence never moves files")
    }

    /// 团队持久化不订阅变更。
    fn watch<'a>(
        &'a self,
        _target: &'a FsTarget,
        _changed: FsWatchCallback,
        _signal: &'a CancellationToken,
    ) -> FsFuture<'a, FsWatchHandle> {
        unreachable!("team persistence never watches paths")
    }

    /// 解析路径；最终条目允许不存在（契约语义）。
    fn resolve<'a>(
        &'a self,
        path: &'a Path,
        cwd: Option<&'a Path>,
        signal: &'a CancellationToken,
    ) -> FsFuture<'a, FsTarget> {
        Box::pin(async move {
            yield_to_peers().await;
            if signal.is_cancelled() {
                return Err(FsError::new(FsErrorCode::Aborted, "cancelled"));
            }
            let resolved = if path.is_absolute() {
                path.to_path_buf()
            } else {
                cwd.unwrap_or_else(|| Path::new(".")).join(path)
            };
            Ok(FsTarget::new(FsTargetKey::new(resolved.clone()), resolved))
        })
    }

    /// 观察元数据；不存在返回 `None`。
    fn stat<'a>(
        &'a self,
        target: &'a FsTarget,
        signal: &'a CancellationToken,
    ) -> FsFuture<'a, Option<FsStat>> {
        Box::pin(async move {
            yield_to_peers().await;
            if signal.is_cancelled() {
                return Err(FsError::new(FsErrorCode::Aborted, "cancelled"));
            }
            let path = self.process_path(target);
            let version = match self.version_of(&path)? {
                Some(version) => version,
                None => return Ok(None),
            };
            let metadata = std::fs::metadata(&path).map_err(io_error)?;
            Ok(Some(FsStat {
                version,
                kind: if metadata.is_dir() {
                    FsEntryType::Directory
                } else {
                    FsEntryType::File
                },
                size: metadata.len(),
                modified: metadata.modified().ok(),
            }))
        })
    }

    /// 读整份 UTF-8 文本。
    fn read_text<'a>(
        &'a self,
        target: &'a FsTarget,
        signal: &'a CancellationToken,
    ) -> FsFuture<'a, FsTextRead> {
        Box::pin(async move {
            yield_to_peers().await;
            if signal.is_cancelled() {
                return Err(FsError::new(FsErrorCode::Aborted, "cancelled"));
            }
            let path = self.process_path(target);
            let version = self
                .version_of(&path)?
                .ok_or_else(|| FsError::new(FsErrorCode::NotFound, "the file does not exist"))?;
            let text = std::fs::read_to_string(&path).map_err(|error| {
                if error.kind() == std::io::ErrorKind::NotFound {
                    FsError::new(FsErrorCode::NotFound, "the file does not exist")
                } else {
                    io_error(error)
                }
            })?;
            Ok(FsTextRead { text, version })
        })
    }

    /// 读受限长度的字节；团队持久化不用它。
    fn read_bytes<'a>(
        &'a self,
        _target: &'a FsTarget,
        _max_bytes: u64,
        _signal: &'a CancellationToken,
    ) -> FsFuture<'a, Vec<u8>> {
        unreachable!("team persistence never reads raw bytes")
    }

    /// 条件写：`CreateIfAbsent` 撞上已有文件报 `AlreadyExists`，版本不符报 `StaleVersion`。
    ///
    /// 父目录**必须已经存在**，缺失时按 `NotFound` 报错（与真实 provider 的错误码一致）。这一条
    /// 是有意比真实 provider 严格：真实的 `write_text` 在 `CreateIfAbsent` 路径上会顺手建出缺失
    /// 的父目录（`ParentDir::open` 逐级 `mkdirat`），在 `ReplaceIfVersion` 路径上则要求父目录存在。
    /// 替身一律要求父目录存在，是为了让"档案层有没有先建团队目录"这件事在测试里真的被检验到
    /// （`TeamPaths::ensure_team_dir`，裁决 53）；否则漏建目录的 bug 会被替身掩盖。
    fn write_text<'a>(
        &'a self,
        target: &'a FsTarget,
        content: &'a str,
        intent: FsWriteIntent,
        signal: &'a CancellationToken,
    ) -> FsFuture<'a, FsWriteOutcome> {
        self.state.writes.fetch_add(1, Ordering::SeqCst);
        Box::pin(async move {
            yield_to_peers().await;
            if signal.is_cancelled() {
                return Err(FsError::new(FsErrorCode::Aborted, "cancelled"));
            }
            if let Some(code) = self.state.fail_write.lock().unwrap().take() {
                return Err(FsError::new(
                    code,
                    "the fake filesystem was scripted to fail this write",
                ));
            }
            if let Some(code) = *self.state.fail_write_always.lock().unwrap() {
                return Err(FsError::new(
                    code,
                    "the fake filesystem was scripted to fail every write",
                ));
            }
            let path = self.process_path(target);
            if let Some(parent) = path.parent()
                && !parent.is_dir()
            {
                return Err(FsError::new(
                    FsErrorCode::NotFound,
                    "the parent directory does not exist",
                ));
            }
            let mut current = self.version_of(&path)?;
            if std::mem::take(&mut *self.state.bump_before_replace.lock().unwrap())
                && current.is_some()
            {
                self.bump_generation(&path);
                current = self.version_of(&path)?;
            }
            match (&intent, &current) {
                (FsWriteIntent::CreateIfAbsent, Some(_)) => {
                    return Err(FsError::new(
                        FsErrorCode::AlreadyExists,
                        "the target already exists",
                    ));
                }
                (FsWriteIntent::ReplaceIfVersion { version }, Some(current))
                    if version != current =>
                {
                    return Err(FsError::new(
                        FsErrorCode::StaleVersion,
                        "the target changed since it was read",
                    ));
                }
                (FsWriteIntent::ReplaceIfVersion { .. }, None) => {
                    return Err(FsError::new(
                        FsErrorCode::StaleVersion,
                        "the target is missing",
                    ));
                }
                _ => {}
            }
            let operation = if current.is_some() {
                FsWriteOperation::Update
            } else {
                FsWriteOperation::Create
            };
            std::fs::write(&path, content).map_err(io_error)?;
            self.bump_generation(&path);
            let version = self.version_of(&path)?;
            Ok(FsWriteOutcome {
                operation,
                version,
                before: None,
                after: content.replace("\r\n", "\n"),
            })
        })
    }
}

/// 直连磁盘的 JSONL 替身：追加一行一条记录，读取时按行解析。
///
/// 与真实的 JSONL 后端语义一致：父目录不存在时追加失败、整行不是合法 JSON 时读取失败
/// （[`StorageError::Json`]）、按记录偏移与条数上限读取。测试可以用 [`DiskJsonl::push_raw`]
/// 直接追加一段**非法**文本，用来构造"损坏分片"——它和真实后端走的是同一条解析失败分支。
///
/// 用它而不是内存映射，是为了让分片只有**一个**事实源：消息箱用文件系统枚举分片、用存储读写
/// 分片，两者必须看到同一个文件。
#[derive(Clone, Default)]
pub struct DiskJsonl;

impl DiskJsonl {
    /// 构造一个直连磁盘的 JSONL 替身。
    pub fn new() -> Self {
        Self
    }

    /// 直接追加一段原始文本（可以不是合法 JSON），用于布置损坏分片。
    pub fn push_raw(&self, path: &Path, line: &str) -> std::io::Result<()> {
        use std::io::Write;
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)?;
        file.write_all(line.as_bytes())?;
        if !line.ends_with('\n') {
            file.write_all(b"\n")?;
        }
        Ok(())
    }

    /// 返回一个分片里的原始行（按 `\n` 切分并去掉末尾空行）。
    pub fn raw_lines(&self, path: &Path) -> Vec<String> {
        std::fs::read_to_string(path)
            .map(|text| {
                text.split('\n')
                    .filter(|line| !line.is_empty())
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default()
    }
}

impl JsonlBackend for DiskJsonl {
    /// 序列化后追加一行；父目录不存在时按契约报 `Io`，与真实后端一致。
    fn append_jsonl(&self, path: PathBuf, entry: Value) -> StorageFuture<'_, ()> {
        Box::pin(async move {
            use std::io::Write;
            let line = serde_json::to_string(&entry)
                .map_err(|source| StorageError::Json { offset: 0, source })?;
            let mut file = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&path)
                .map_err(|source| StorageError::Io {
                    stage: StorageStage::Open,
                    source,
                    rolled_back: false,
                })?;
            file.write_all(line.as_bytes())
                .and_then(|()| file.write_all(b"\n"))
                .and_then(|()| file.flush())
                .map_err(|source| StorageError::Io {
                    stage: StorageStage::Write,
                    source,
                    rolled_back: false,
                })
        })
    }

    /// 按记录偏移读取；坏行返回 [`StorageError::Json`]，与真实后端一致。
    fn read_jsonl(
        &self,
        path: PathBuf,
        offset: u64,
        limit: usize,
    ) -> StorageFuture<'_, Vec<Value>> {
        Box::pin(async move {
            let text = std::fs::read_to_string(&path).map_err(|source| {
                if source.kind() == std::io::ErrorKind::NotFound {
                    StorageError::FileNotFound
                } else {
                    StorageError::Io {
                        stage: StorageStage::Read,
                        source,
                        rolled_back: false,
                    }
                }
            })?;
            let mut records = Vec::new();
            for (index, line) in text.split('\n').filter(|line| !line.is_empty()).enumerate() {
                if (index as u64) < offset {
                    continue;
                }
                if records.len() >= limit {
                    break;
                }
                let record =
                    serde_json::from_str::<Value>(line).map_err(|source| StorageError::Json {
                        offset: index as u64,
                        source,
                    })?;
                records.push(record);
            }
            Ok(records)
        })
    }

    /// 替身没有在途追加：屏障立即完成。
    fn flush_jsonl(&self, _path: PathBuf) -> StorageFuture<'_, ()> {
        Box::pin(async { Ok(()) })
    }

    /// 替身没有写入器句柄：关闭是空操作。
    fn close_jsonl(&self, _path: PathBuf) -> StorageFuture<'_, ()> {
        Box::pin(async { Ok(()) })
    }

    /// 团队持久化不修复 JSONL 尾行：被调用即说明执行层越界。
    fn repair_jsonl_tail(&self, _path: PathBuf) -> StorageFuture<'_, JsonlRepairReport> {
        unreachable!("team persistence never repairs a JSONL tail")
    }
}

impl DatabaseOpener for DiskJsonl {
    /// 团队持久化不打开数据库。
    fn open_database(&self, _path: PathBuf) -> StorageFuture<'_, DatabaseHandle> {
        unreachable!("team persistence never opens a database")
    }
}

impl FileBackend for DiskJsonl {
    /// 团队持久化不整文件保存：被调用即说明执行层越界。
    fn save_file(&self, _path: PathBuf, _data: Vec<u8>) -> StorageFuture<'_, u64> {
        unreachable!("team persistence never saves whole ordinary files")
    }

    /// 团队持久化不按偏移读普通文件。
    fn read_file(&self, _path: PathBuf, _offset: u64, _limit: usize) -> StorageFuture<'_, Vec<u8>> {
        unreachable!("team persistence never reads ordinary files by offset")
    }

    /// 删除一个分片；不存在时按契约返回成功。
    fn delete_file(&self, path: PathBuf) -> StorageFuture<'_, ()> {
        Box::pin(async move {
            match std::fs::remove_file(&path) {
                Ok(()) => Ok(()),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
                Err(source) => Err(StorageError::Io {
                    stage: StorageStage::Delete,
                    source,
                    rolled_back: false,
                }),
            }
        })
    }

    /// 分片是否存在。
    fn file_exists(&self, path: PathBuf) -> StorageFuture<'_, bool> {
        Box::pin(async move { Ok(path.is_file()) })
    }
}

/// 把直连磁盘的 JSONL 替身包装成真实的存储服务句柄。
///
/// 三个介质共用同一个替身：团队持久化只用 JSONL 与普通文件，数据库入口被调用即
/// `unreachable!`。
pub fn storage_service(storage: DiskJsonl) -> Arc<StorageService> {
    Arc::new(StorageService::new(
        Arc::new(storage.clone()),
        Arc::new(storage.clone()),
        Arc::new(storage),
    ))
}

/// 会话元数据替身：会话标识 →（`(plugin_name, name)` → 值）。
///
/// 只保存投影，不模拟 transcript 事件：团队层的用例关心的是"游标记在哪个键上、值是不是契约
/// 形状、会话关闭时写入会不会被拒"，这三件事都不需要事件日志。
#[derive(Clone, Default)]
pub struct FakeSessionMeta {
    /// 共享状态；克隆只复制这个 `Arc`。
    state: Arc<MetaState>,
}

/// 替身的共享状态。
#[derive(Default)]
struct MetaState {
    /// 每会话的元数据投影。
    metas: Mutex<HashMap<SessionId, MetaSnapshot>>,
    /// 为真时写入一律返回 `NotActive`：模拟会话已关闭。
    not_active: AtomicBool,
    /// 为真时删除一律返回 `Persist`：模拟指针删不掉的收场故障。
    delete_fails: AtomicBool,
}

impl FakeSessionMeta {
    /// 构造一个允许写入的替身。
    pub fn new() -> Self {
        Self::default()
    }

    /// 脚本化：之后每次写入都返回 [`MetaError::NotActive`]。
    pub fn script_not_active(&self) {
        self.state.not_active.store(true, Ordering::SeqCst);
    }

    /// 脚本化：之后每次删除都返回 [`MetaError::Persist`]（收场时指针删不掉）。
    pub fn script_delete_failure(&self) {
        self.state.delete_fails.store(true, Ordering::SeqCst);
    }

    /// 读一项元数据；用于断言写入方插件名与字段名。
    pub fn get(&self, session_id: &SessionId, plugin_name: &str, name: &str) -> Option<MetaValue> {
        let key: MetaKey = (plugin_name.to_owned(), name.to_owned());
        self.state
            .metas
            .lock()
            .unwrap()
            .get(session_id)
            .and_then(|metas| metas.get(&key))
            .cloned()
    }

    /// 返回一个会话里全部元数据键。
    pub fn keys(&self, session_id: &SessionId) -> Vec<MetaKey> {
        self.state
            .metas
            .lock()
            .unwrap()
            .get(session_id)
            .map(|metas| metas.keys().cloned().collect())
            .unwrap_or_default()
    }

    /// 在锁内读改写一份投影。
    fn with<R>(&self, update: impl FnOnce(&mut HashMap<SessionId, MetaSnapshot>) -> R) -> R {
        update(&mut self.state.metas.lock().unwrap())
    }
}

impl SessionMetaApi for FakeSessionMeta {
    /// 写入一项元数据；被脚本化成"会话已关闭"时返回 `NotActive`。
    fn set_session_meta<'a>(
        &'a self,
        params: SetSessionMetaParams,
    ) -> BoxFuture<'a, Result<MetaReceipt, MetaError>> {
        Box::pin(async move {
            if self.state.not_active.load(Ordering::SeqCst) {
                return Err(MetaError::NotActive {
                    session_id: params.session_id.to_string(),
                });
            }
            let key: MetaKey = (params.plugin_name.clone(), params.name.clone());
            let snapshot = self.with(|metas| {
                let session = metas.entry(params.session_id.clone()).or_default();
                session.insert(key.clone(), params.value.clone());
                session.clone()
            });
            let revision = snapshot.len() as u64;
            Ok(MetaReceipt {
                session_id: params.session_id,
                transcript_revision: revision,
                metadata_projection_revision: revision,
                projection_version: META_PROJECTION_VERSION,
                changed_entries: vec![MetaChangedEntry {
                    plugin_name: params.plugin_name,
                    name: params.name,
                    value: Some(params.value),
                    source: MetadataEventSource::Set,
                    transcript_revision: revision,
                    metadata_projection_revision: revision,
                }],
                effective_snapshot: snapshot,
            })
        })
    }

    /// 读一项元数据；不存在返回 `None`。
    fn get_session_meta<'a>(
        &'a self,
        session_id: &'a SessionId,
        plugin_name: &'a str,
        name: &'a str,
    ) -> BoxFuture<'a, Result<Option<MetaValue>, MetaError>> {
        Box::pin(async move { Ok(self.get(session_id, plugin_name, name)) })
    }

    /// 读整个会话的元数据快照。
    fn get_session_metas<'a>(
        &'a self,
        session_id: &'a SessionId,
    ) -> BoxFuture<'a, Result<MetaSnapshot, MetaError>> {
        Box::pin(async move {
            Ok(self
                .with(|metas| metas.get(session_id).cloned())
                .unwrap_or_default())
        })
    }

    /// 删除一项元数据；未命中同样返回回执，被脚本化时返回 `Persist`。
    fn delete_session_meta_key<'a>(
        &'a self,
        params: DeleteSessionMetaParams,
    ) -> BoxFuture<'a, Result<MetaReceipt, MetaError>> {
        Box::pin(async move {
            if self.state.delete_fails.load(Ordering::SeqCst) {
                return Err(MetaError::Persist {
                    name: params.name.clone(),
                    reason: "the fake metadata store was scripted to fail this deletion".to_owned(),
                });
            }
            let key: MetaKey = (params.plugin_name.clone(), params.name.clone());
            let snapshot = self.with(|metas| {
                let session = metas.entry(params.session_id.clone()).or_default();
                session.remove(&key);
                session.clone()
            });
            let revision = snapshot.len() as u64;
            Ok(MetaReceipt {
                session_id: params.session_id,
                transcript_revision: revision,
                metadata_projection_revision: revision,
                projection_version: META_PROJECTION_VERSION,
                changed_entries: vec![MetaChangedEntry {
                    plugin_name: params.plugin_name,
                    name: params.name,
                    value: None,
                    source: MetadataEventSource::Delete,
                    transcript_revision: revision,
                    metadata_projection_revision: revision,
                }],
                effective_snapshot: snapshot,
            })
        })
    }

    /// 删除一个会话的全部元数据。
    fn delete_session_meta<'a>(
        &'a self,
        session_id: &'a SessionId,
    ) -> BoxFuture<'a, Result<(), MetaError>> {
        Box::pin(async move {
            self.with(|metas| metas.remove(session_id));
            Ok(())
        })
    }
}

impl SessionMetaLifecycle for FakeSessionMeta {
    /// 替身不做代次管理：恒返回同一个代次。
    fn session_opened(&self, _session_id: &SessionId) -> u64 {
        1
    }

    /// 替身没有关闭流程：返回当前代次。
    fn begin_closing(&self, _session_id: &SessionId) -> Option<u64> {
        Some(1)
    }

    /// 替身没有在途许可：收尾立即完成。
    fn finish_closing<'a>(
        &'a self,
        _session_id: &'a SessionId,
        _generation: u64,
    ) -> BoxFuture<'a, ()> {
        Box::pin(async {})
    }
}

/// 把会话元数据替身包装成真实的会话元数据服务句柄。
///
/// `api` 与 `lifecycle` 共用同一份替身：用例既能驱动门闩也能读回写入的元数据。
pub fn session_meta_service(meta: FakeSessionMeta) -> Arc<SessionMetaService> {
    Arc::new(SessionMetaService {
        api: Box::new(meta.clone()),
        lifecycle: Box::new(meta),
    })
}

// ---------------------------------------------------------------------------
// 装配用的契约级替身：工具运行时、附件服务、特性开关
// ---------------------------------------------------------------------------

/// 一条已受理的工具登记：名称、授权范围、定义本身与登记元数据。
struct RegisteredTool {
    /// 注册名。
    name: ToolName,
    /// 授权范围（装配给的根范围）。
    scope: ScopeKey,
    /// 定义本身：调用时由替身按它执行。
    definition: ToolDefinition,
    /// 登记时由装配给出的 owner（回执身份的一部分）。
    owner: ToolRegistrationOwner,
    /// 来源标识。
    source: ToolSourceId,
    /// 登记时 `options.enabled` 的取值：禁用的登记仍占位，但不参与查找与 schema 投影。
    enabled: bool,
    /// 这一代登记的编号。
    generation: u64,
}

/// 工具运行时替身的共享状态。
#[derive(Default)]
struct ToolRuntimeState {
    /// 在册的工具，按登记顺序。
    registrations: Vec<RegisteredTool>,
    /// 全部登记过的工具名，按登记顺序（注销后仍保留，供断言"注册过什么"）。
    registered: Vec<String>,
    /// 被注销的工具名，按调用顺序。
    unregistered: Vec<String>,
    /// 被排空过的工具名，按调用顺序。
    drained: Vec<String>,
    /// 已准备、尚未调用的执行，按调用标识索引。
    preparations: BTreeMap<String, ToolExecution>,
    /// 被调用过的工具名，按调用顺序。
    invocations: Vec<String>,
    /// 跨动作的事件名，按发生顺序：`register:<name>` / `unregister:<name>` / `drain:<name>` /
    /// `invoke:<name>`。用例靠它断言清理步骤之间的先后。
    events: Vec<String>,
    /// 下一代登记编号。
    next_generation: u64,
}

/// `ToolRuntimeService` 的内存后端：登记、注销、排空、准备与调用都按契约语义实现。
///
/// 与真实实现的差别只在"能力"上：它不做授权校验、不排队、不在代次之间迁移，也从不拒绝一次
/// 已经找到定义的调用。用例因此可以断言**装配做了什么**（登记了哪些工具、注销与排空的顺序），
/// 以及**工具被调用时返回了什么**——不需要一个真的调度器。
///
/// `prepare` 把 `ToolExecution` 存进内部表、`invoke` 按调用标识取回并交给定义自己的执行体，因此
/// 一次调用真的走完"工具运行时 → 定义 → 执行体"这条链，而不是直接调定义。
#[derive(Clone, Default)]
pub struct FakeToolRuntime {
    /// 共享状态；克隆只复制这个 `Arc`。
    state: Arc<Mutex<ToolRuntimeState>>,
}

impl FakeToolRuntime {
    /// 构造一个空的后端。
    pub fn new() -> Self {
        Self::default()
    }

    /// 取共享状态；`Mutex` 中毒时沿用内部数据。
    fn locked(&self) -> std::sync::MutexGuard<'_, ToolRuntimeState> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// 全部登记过的工具名，按登记顺序。
    pub fn registered_names(&self) -> Vec<String> {
        self.locked().registered.clone()
    }

    /// 当前在册的工具名，按登记顺序。
    pub fn active_names(&self) -> Vec<String> {
        self.locked()
            .registrations
            .iter()
            .map(|tool| tool.name.as_str().to_owned())
            .collect()
    }

    /// 被注销的工具名，按注销顺序。
    pub fn unregistered_names(&self) -> Vec<String> {
        self.locked().unregistered.clone()
    }

    /// 被排空的工具名，按排空顺序。
    pub fn drained_names(&self) -> Vec<String> {
        self.locked().drained.clone()
    }

    /// 被调用过的工具名，按调用顺序。
    pub fn invoked_names(&self) -> Vec<String> {
        self.locked().invocations.clone()
    }

    /// 跨动作的事件名，按发生顺序（见 `ToolRuntimeState::events` 的说明）。
    pub fn events(&self) -> Vec<String> {
        self.locked().events.clone()
    }

    /// 按名称取一份在册定义（没有时 `None`）；用于核对注册选项对齐。
    pub fn definition(&self, name: &str) -> Option<ToolDefinition> {
        self.locked()
            .registrations
            .iter()
            .find(|tool| tool.name.as_str() == name)
            .map(|tool| tool.definition.clone())
    }

    /// 一个在册登记的 `options.enabled` 取值；没有登记时 `None`。
    ///
    /// 装配应当把四个工具都登记成**启用**；禁用的登记既不参与查找也不参与 schema 投影，静默降级成
    /// "注册了但模型看不见"，因此这个字段值得直接断言。
    pub fn enabled(&self, name: &str) -> Option<bool> {
        self.locked()
            .registrations
            .iter()
            .find(|tool| tool.name.as_str() == name)
            .map(|tool| tool.enabled)
    }

    /// 在册登记是否全部启用（空表返回 `true`）。
    pub fn all_enabled(&self) -> bool {
        self.locked().registrations.iter().all(|tool| tool.enabled)
    }

    /// 按名称造一份展示信息；没有登记时 `None`。
    fn info(&self, name: &ToolName) -> Option<ToolInfo> {
        let state = self.locked();
        let tool = state.registrations.iter().find(|tool| tool.name == *name)?;
        Some(ToolInfo {
            scope: tool.scope.clone(),
            schema: tool.definition.schema(),
            aliases: Vec::new(),
            source: tool.source.clone(),
            owner: tool.owner.clone(),
            generation: tool.generation,
            display_order: 0,
            required_capabilities: tool.definition.required_capabilities.clone(),
            effect: tool.definition.effect(),
            subject_path: None,
        })
    }

    /// 按名称取一份定义的克隆（用于在没有锁的情况下执行）。
    fn definition_by_name(&self, name: &ToolName) -> Result<ToolDefinition, ToolRuntimeError> {
        self.locked()
            .registrations
            .iter()
            .find(|tool| tool.name == *name)
            .map(|tool| tool.definition.clone())
            .ok_or_else(|| ToolRuntimeError::NotFound { name: name.clone() })
    }
}

impl ToolCatalog for FakeToolRuntime {
    /// 登记一个定义并发出回执；同名重复按契约拒绝。
    fn register(
        &self,
        scope: &ScopeKey,
        definition: ToolDefinition,
        options: ToolRegistrationOptions,
    ) -> Result<ToolRegistration, ToolRuntimeError> {
        let mut state = self.locked();
        if state
            .registrations
            .iter()
            .any(|tool| tool.name == definition.name)
        {
            return Err(ToolRuntimeError::Duplicate {
                name: definition.name,
            });
        }
        let generation = state.next_generation;
        state.next_generation = state.next_generation.saturating_add(1);
        let name = definition.name.clone();
        state.registered.push(name.as_str().to_owned());
        state.events.push(format!("register:{}", name.as_str()));
        state.registrations.push(RegisteredTool {
            name: name.clone(),
            scope: scope.clone(),
            definition,
            owner: options.owner,
            source: options.source,
            enabled: options.enabled,
            generation,
        });
        Ok(ToolRegistration::new(scope.clone(), name, generation))
    }

    /// 按回执注销一个在册定义；返回它之前是否存在。
    fn unregister(&self, registration: &ToolRegistration) -> Result<bool, ToolRuntimeError> {
        let mut state = self.locked();
        let name = registration.name().as_str().to_owned();
        let before = state.registrations.len();
        state
            .registrations
            .retain(|tool| tool.name != *registration.name());
        state.unregistered.push(name);
        state
            .events
            .push(format!("unregister:{}", registration.name().as_str()));
        Ok(state.registrations.len() != before)
    }

    /// 模型侧 schema 查询不在装配用例的路径上：被调用即说明执行层越界。
    fn schemas(&self, _query: &ToolSchemaQuery) -> Result<ToolSchemaSnapshot, ToolRuntimeError> {
        unreachable!("the assembly tests never query the model-facing schema snapshot")
    }

    /// 按名称与访问策略查一份展示信息；不在册或不许可见时 `None`。
    fn lookup(
        &self,
        name: &ToolName,
        access: &ToolAccessPolicy,
    ) -> Result<Option<ToolInfo>, ToolRuntimeError> {
        if !access.permits_name(name) {
            return Ok(None);
        }
        Ok(self.info(name))
    }
}

impl ToolGateway for FakeToolRuntime {
    /// 找到定义、造好已准备调用，并把执行体存到内部表里等 `invoke` 取回。
    fn prepare<'a>(
        &'a self,
        call: ToolCall,
        context: ToolCallContext,
    ) -> ToolPreparationFuture<'a> {
        Box::pin(async move {
            let definition = self.definition_by_name(&call.name)?;
            let info = self
                .info(&call.name)
                .ok_or_else(|| ToolRuntimeError::NotFound {
                    name: call.name.clone(),
                })?;
            let mode = definition.execution_mode(&call.arguments);
            let call = Arc::new(call);
            let arguments = Arc::new(call.arguments.clone());
            let data = ToolPreparedData::new(
                call.clone(),
                arguments.clone(),
                context.clone(),
                Arc::new(info.clone()),
                mode,
            );
            let execution = ToolExecution::new(
                ToolPreparedData::new(call.clone(), arguments, context, Arc::new(info), mode),
                ToolExecutionFeedback::new(|_| Ok(())),
            );
            self.locked()
                .preparations
                .insert(call.call_id.as_str().to_owned(), execution);
            let binding = call.call_id.as_str().to_owned();
            Ok(ToolPreparation::Ready(ToolPreparedCall::new(
                Arc::new(data),
                binding,
            )))
        })
    }

    /// 已准备调用的执行模式来自定义自己的解析器。
    fn execution_mode(
        &self,
        prepared: &ToolPreparedCall,
    ) -> Result<ToolExecutionMode, ToolRuntimeError> {
        let call = prepared.data().call();
        let definition = self.definition_by_name(&call.name)?;
        Ok(definition.execution_mode(prepared.data().effective_arguments()))
    }

    /// 取回准备时存下的执行体，交给定义自己的执行体跑完，再把原始输出按描述器物化。
    fn invoke<'a>(
        &'a self,
        prepared: ToolPreparedCall,
    ) -> ToolRuntimeFuture<'a, Arc<ToolInvocationResult>> {
        Box::pin(async move {
            let data = prepared.data();
            let call = data.call().clone();
            let arguments = data.effective_arguments().clone();
            let caller = data.context().access().caller().reference();
            let definition = self.definition_by_name(&call.name)?;
            let execution = self
                .locked()
                .preparations
                .remove(call.call_id.as_str())
                .ok_or(ToolRuntimeError::InvalidPreparation)?;
            self.locked()
                .invocations
                .push(call.name.as_str().to_owned());
            self.locked()
                .events
                .push(format!("invoke:{}", call.name.as_str()));
            let outcome = match definition.execute(execution).await? {
                ToolBodyOutput::Produced(raw) => {
                    ToolOutcome::Completed(definition.describe_output(&raw)?)
                }
                ToolBodyOutput::Denied { reason, code } => ToolOutcome::Denied { reason, code },
            };
            Ok(Arc::new(ToolInvocationResult::new(
                Arc::new(call),
                caller,
                Some(Arc::new(arguments)),
                None,
                Ok(outcome),
                ToolExecutionState::Returned,
            )))
        })
    }

    /// 预检拒绝不在装配用例的路径上：被调用即说明执行层越界。
    fn reject<'a>(
        &'a self,
        _call: ToolCall,
        _context: ToolCallContext,
        _error: ToolRuntimeError,
    ) -> ToolRuntimeFuture<'a, Arc<ToolInvocationResult>> {
        unreachable!("the assembly tests never reject a call before dispatch")
    }
}

impl ToolRuntimeBackend for FakeToolRuntime {
    /// 记录一次排空；真实实现等的是在途调用，替身没有在途调用。
    fn drain_registration<'a>(
        &'a self,
        registration: &'a ToolRegistration,
    ) -> ToolRuntimeFuture<'a, ()> {
        self.locked()
            .drained
            .push(registration.name().as_str().to_owned());
        self.locked()
            .events
            .push(format!("drain:{}", registration.name().as_str()));
        Box::pin(async { Ok::<(), ToolRuntimeError>(()) })
    }

    /// 守卫登记不在装配用例的路径上。
    fn register_guard(
        &self,
        _binding: ToolGuardBinding,
    ) -> Result<ToolGuardRegistration, ToolRuntimeError> {
        unreachable!("the assembly tests never register a tool guard")
    }

    /// 守卫注销不在装配用例的路径上。
    fn unregister_guard(
        &self,
        _registration: &ToolGuardRegistration,
    ) -> Result<bool, ToolRuntimeError> {
        unreachable!("the assembly tests never unregister a tool guard")
    }

    /// 结果后置不在装配用例的路径上。
    fn register_after(
        &self,
        _binding: ToolAfterBinding,
    ) -> Result<ToolAfterRegistration, ToolRuntimeError> {
        unreachable!("the assembly tests never register an after policy")
    }

    /// 结果后置注销不在装配用例的路径上。
    fn unregister_after(
        &self,
        _registration: &ToolAfterRegistration,
    ) -> Result<bool, ToolRuntimeError> {
        unreachable!("the assembly tests never unregister an after policy")
    }

    /// 结果后置排空不在装配用例的路径上。
    fn drain_after<'a>(
        &'a self,
        _registration: &'a ToolAfterRegistration,
    ) -> ToolRuntimeFuture<'a, ()> {
        unreachable!("the assembly tests never drain an after policy")
    }

    /// 输入重写不在装配用例的路径上。
    fn register_rewrite(
        &self,
        _binding: ToolInputRewriteBinding,
    ) -> Result<ToolInputRewriteRegistration, ToolRuntimeError> {
        unreachable!("the assembly tests never register an input rewrite")
    }

    /// 输入重写注销不在装配用例的路径上。
    fn unregister_rewrite(
        &self,
        _registration: &ToolInputRewriteRegistration,
    ) -> Result<bool, ToolRuntimeError> {
        unreachable!("the assembly tests never unregister an input rewrite")
    }

    /// 执行扩展不在装配用例的路径上。
    fn register_execution(
        &self,
        _binding: ToolExecutionBinding,
    ) -> Result<ToolExecutionRegistration, ToolRuntimeError> {
        unreachable!("the assembly tests never register an execution extension")
    }

    /// 执行扩展注销不在装配用例的路径上。
    fn unregister_execution(
        &self,
        _registration: &ToolExecutionRegistration,
    ) -> Result<bool, ToolRuntimeError> {
        unreachable!("the assembly tests never unregister an execution extension")
    }

    /// 执行扩展排空不在装配用例的路径上。
    fn drain_execution<'a>(
        &'a self,
        _registration: &'a ToolExecutionRegistration,
    ) -> ToolRuntimeFuture<'a, ()> {
        unreachable!("the assembly tests never drain an execution extension")
    }

    /// 审批询问不在装配用例的路径上。
    fn register_ask(
        &self,
        _binding: ToolAskBinding,
    ) -> Result<ToolAskRegistration, ToolRuntimeError> {
        unreachable!("the assembly tests never register an ask handler")
    }

    /// 审批询问注销不在装配用例的路径上。
    fn unregister_ask(
        &self,
        _registration: &ToolAskRegistration,
    ) -> Result<bool, ToolRuntimeError> {
        unreachable!("the assembly tests never unregister an ask handler")
    }

    /// 执行前策略不在装配用例的路径上。
    fn register_before(
        &self,
        _binding: ToolBeforeBinding,
    ) -> Result<ToolBeforeRegistration, ToolRuntimeError> {
        unreachable!("the assembly tests never register a before policy")
    }

    /// 执行前策略注销不在装配用例的路径上。
    fn unregister_before(
        &self,
        _registration: &ToolBeforeRegistration,
    ) -> Result<bool, ToolRuntimeError> {
        unreachable!("the assembly tests never unregister a before policy")
    }
}

/// 把工具运行时替身包装成可以交给装配的真实服务句柄。
pub fn tool_runtime_service(runtime: FakeToolRuntime) -> Arc<ToolRuntimeService> {
    Arc::new(ToolRuntimeService::new(Arc::new(runtime)))
}

/// 附件服务替身：记录静态段与已注册的序列化器，并能按请求求值。
///
/// 它只实现装配关心的四件事：登记静态段、注销静态段、登记序列化器、按请求求值。求值走的是
/// 装配注册的那份闭包，因此用例可以断言"静态段真的产出了附件"，而不只是"注册函数被调用"。
#[derive(Clone, Default)]
pub struct FakeAttachments {
    /// 共享状态；克隆只复制这个 `Arc`。
    state: Arc<Mutex<FakeAttachmentsState>>,
}

/// 替身的共享状态。
#[derive(Default)]
struct FakeAttachmentsState {
    /// 已注册的序列化器，按注册顺序。
    serializers: Vec<(String, Box<dyn AttachmentSerializeService>)>,
    /// 已注册的静态段：编号、名称、求值函数。
    sections: Vec<(u64, String, Arc<StaticAttachmentProvider>)>,
}

impl FakeAttachments {
    /// 构造一个空的替身。
    pub fn new() -> Self {
        Self::default()
    }

    /// 取共享状态；`Mutex` 中毒时沿用内部数据。
    fn locked(&self) -> std::sync::MutexGuard<'_, FakeAttachmentsState> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// 当前已注册的静态段名，按注册顺序。
    pub fn section_names(&self) -> Vec<String> {
        self.locked()
            .sections
            .iter()
            .map(|(_, name, _)| name.clone())
            .collect()
    }

    /// 已注册的序列化服务对应的提供方类型，按注册顺序。
    pub fn serializer_subtypes(&self) -> Vec<String> {
        self.locked()
            .serializers
            .iter()
            .map(|(subtype, _)| subtype.clone())
            .collect()
    }

    /// 按请求对全部静态段求值（等价于 `ContextAttachmentsService` 的静态段入口）。
    pub fn static_attachments(
        &self,
        context: &AttachmentContext,
    ) -> Result<Vec<AttachmentMessage>, SessionError> {
        ContextAttachmentsApi::static_attachments(self, context)
    }

    /// 包装成可以交给装配的真实服务句柄。
    pub fn service(&self) -> Arc<ContextAttachmentsService> {
        Arc::new(ContextAttachmentsService {
            api: Box::new(self.clone()),
        })
    }
}

impl ContextAttachmentsApi for FakeAttachments {
    /// 替身不派发收集 waterfall：没有订阅方时累加器里的附件原样返回。
    fn collect_attachments<'a>(
        &'a self,
        payload: AttachmentCollectPayload,
    ) -> BoxFuture<'a, Result<Vec<AttachmentMessage>, SessionError>> {
        Box::pin(async move { Ok(payload.attachments) })
    }

    /// 按注册顺序对每个静态段求值并汇总；某一段求值失败时原样返回它的错误。
    fn static_attachments(
        &self,
        context: &AttachmentContext,
    ) -> Result<Vec<AttachmentMessage>, SessionError> {
        let state = self.locked();
        let mut attachments = Vec::new();
        for (_, _, provider) in &state.sections {
            attachments.extend(provider(context)?);
        }
        Ok(attachments)
    }

    /// 按附件的提供方类型找已注册的序列化服务并转换；没有登记的服务时按契约返回
    /// `SessionError::InvalidInput`，转换失败时返回序列化服务给出的错误。
    fn serialize_attachment(
        &self,
        _session_id: &SessionId,
        message: &AttachmentMessage,
    ) -> Result<AdapterMessage, SessionError> {
        let state = self.locked();
        state
            .serializers
            .iter()
            .find(|(registered, _)| registered == &message.subtype)
            .ok_or_else(|| {
                SessionError::InvalidInput(format!(
                    "no serializer registered for attachment subtype {:?}",
                    message.subtype
                ))
            })
            .and_then(|(_, serializer)| serializer.serialize_attachment(message))
    }

    /// 登记一个序列化服务；同一提供方类型重复登记按契约拒绝。
    fn register_attachment_serialize_service(
        &self,
        subtype: &str,
        serializer: Box<dyn AttachmentSerializeService>,
    ) -> Result<(), SessionError> {
        let mut state = self.locked();
        if state
            .serializers
            .iter()
            .any(|(registered, _)| registered == subtype)
        {
            return Err(SessionError::InvalidInput("already registered".to_owned()));
        }
        state.serializers.push((subtype.to_owned(), serializer));
        Ok(())
    }

    /// 登记一个静态段；空名与重名按契约拒绝。
    fn register_static_section(
        &self,
        name: &str,
        get_attachment: Arc<StaticAttachmentProvider>,
    ) -> Result<AttachmentSectionHandle, SessionError> {
        let name = name.trim();
        if name.is_empty() {
            return Err(SessionError::InvalidInput("empty name".to_owned()));
        }
        let mut state = self.locked();
        if state.sections.iter().any(|(_, taken, _)| taken == name) {
            return Err(SessionError::InvalidInput("duplicate name".to_owned()));
        }
        let id = state.sections.len() as u64 + 1;
        state.sections.push((id, name.to_owned(), get_attachment));
        Ok(AttachmentSectionHandle { id })
    }

    /// 注销一个静态段；句柄不存在时幂等。
    fn unregister_static_section(
        &self,
        handle: AttachmentSectionHandle,
    ) -> Result<(), SessionError> {
        self.locked().sections.retain(|(id, _, _)| *id != handle.id);
        Ok(())
    }
}

/// 特性开关替身：按脚本回答一个布尔值，并为 `subscribe` 提供一条永不发布的版本通道。
#[derive(Clone)]
pub struct FakeFeatureFlags {
    /// 键 → 取值；没有登记的键按"未知"回答（`is_on` 因此是 `false`）。
    values: Arc<Mutex<BTreeMap<String, bool>>>,
    /// 版本通道；替身从不发布新版本，接收方只会看到初始值。
    revisions: watch::Sender<u64>,
}

impl FakeFeatureFlags {
    /// 构造一个所有键都未登记的替身。
    pub fn new() -> Self {
        let (revisions, _receiver) = watch::channel(0);
        Self {
            values: Arc::default(),
            revisions,
        }
    }

    /// 脚本化一个键的取值。
    pub fn set(&self, key: &str, on: bool) {
        self.values
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(key.to_owned(), on);
    }

    /// 包装成可以交给装配的真实服务句柄。
    pub fn service(&self) -> Arc<FeatureFlagSdk> {
        Arc::new(FeatureFlagSdk::new(Arc::new(self.clone())))
    }
}

impl Default for FakeFeatureFlags {
    /// 与 [`FakeFeatureFlags::new`] 相同。
    fn default() -> Self {
        Self::new()
    }
}

impl FeatureFlagBackend for FakeFeatureFlags {
    /// 已登记的键回答布尔值；未登记的键回答"未知"。
    ///
    /// 来源必须是**非** `Default`：契约把 `FeatureSource::Default` 定义为"没有配置值"，
    /// `get_feature_value` 见到它就返回调用方的缺省值，脚本化的 `false` 会被静默忽略。
    fn evaluate(&self, key: &str, _attributes: &FeatureAttributes) -> Option<FeatureEvaluation> {
        self.values
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(key)
            .map(|on| FeatureEvaluation::new(Value::Bool(*on), FeatureSource::Force))
    }

    /// 版本通道：替身从不推新版本。
    fn subscribe(&self) -> watch::Receiver<u64> {
        self.revisions.subscribe()
    }
}

/// 子代理元数据存储的内存替身：按 `(父会话, 子代理)` 保存，天然可 `Clone` 共享同一份状态。
///
/// 结果层只会「读回已有文件、补终态、整体替换」，因此这个替身只需要保存最后一次写入的内容；
/// 用例用它断言终态回写真的发生了、且身份字段没有被第二次写入清掉。
#[derive(Clone, Default)]
pub struct FakeMetadataStore {
    /// `(父会话, 子代理)` 到最新一份元数据的映射。
    records: Arc<Mutex<HashMap<(String, String), SubagentMetadata>>>,
}

impl FakeMetadataStore {
    /// 构造一份空的元数据存储替身。
    pub fn new() -> Self {
        Self::default()
    }

    /// 预先放入一份元数据，模拟派发时已经写下的身份字段。
    pub fn insert(&self, location: &SubagentMetadataLocation, metadata: SubagentMetadata) {
        self.records
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(key(location), metadata);
    }

    /// 读回一份元数据；没有写入过时返回 `None`。
    pub fn get(&self, location: &SubagentMetadataLocation) -> Option<SubagentMetadata> {
        self.records
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(&key(location))
            .cloned()
    }
}

/// 替身内部使用的键：父会话与子代理标识。
fn key(location: &SubagentMetadataLocation) -> (String, String) {
    (
        location.parent_session_id.to_string(),
        location.agent_id.to_string(),
    )
}

impl SubagentMetadataStore for FakeMetadataStore {
    /// 整体替换一份元数据。
    fn write_metadata<'a>(
        &'a self,
        location: &'a SubagentMetadataLocation,
        metadata: SubagentMetadata,
    ) -> BoxFuture<'a, Result<(), SubagentError>> {
        Box::pin(async move {
            self.records
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .insert(key(location), metadata);
            Ok(())
        })
    }

    /// 读回一份元数据；没有记录时返回 `None`。
    fn read_metadata<'a>(
        &'a self,
        location: &'a SubagentMetadataLocation,
    ) -> BoxFuture<'a, Result<Option<SubagentMetadata>, SubagentError>> {
        Box::pin(async move { Ok(self.get(location)) })
    }
}

/// 隔离工作副本替身：记录建立与收尾，并允许脚本化建立失败。
///
/// 不碰真实磁盘：路径按会话标识拼在系统临时目录下，用例据此断言“结果里的路径与分支来自同一次
/// 建立”。可用性按构造决定：不可用替身用来钉住“请求隔离而宿主没有能力时在任何会话动作之前
/// 拒绝”。收尾一律回答“无未提交变更、已删除”——有变更保留的分支由适配器测试覆盖。
#[derive(Clone)]
pub struct FakeWorkspace {
    /// 共享状态；克隆只复制这个 `Arc`。
    state: Arc<WorkspaceState>,
}

/// 替身的共享状态。
struct WorkspaceState {
    /// 宿主是否提供隔离能力（`is_available` 的答案）。
    available: bool,
    /// 置位后 `create` 失败，而 `is_available` 仍为真：模拟“能力在、这次建立失败”。
    create_fails: AtomicBool,
    /// 已建立副本的会话，按建立顺序。
    creations: Mutex<Vec<SessionId>>,
    /// 已收尾副本的会话，按收尾顺序。
    releases: Mutex<Vec<SessionId>>,
}

impl FakeWorkspace {
    /// 构造一个可用的隔离副本替身。
    pub fn available() -> Self {
        Self {
            state: Arc::new(WorkspaceState {
                available: true,
                create_fails: AtomicBool::new(false),
                creations: Mutex::new(Vec::new()),
                releases: Mutex::new(Vec::new()),
            }),
        }
    }

    /// 构造一个不可用的隔离副本替身：等价于宿主没有挂载会话 worktree 服务。
    pub fn disabled() -> Self {
        Self {
            state: Arc::new(WorkspaceState {
                available: false,
                create_fails: AtomicBool::new(false),
                creations: Mutex::new(Vec::new()),
                releases: Mutex::new(Vec::new()),
            }),
        }
    }

    /// 已建立副本的会话，按建立顺序。
    pub fn creations(&self) -> Vec<SessionId> {
        self.state
            .creations
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    /// 已收尾副本的会话，按收尾顺序。
    pub fn releases(&self) -> Vec<SessionId> {
        self.state
            .releases
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    /// 脚本化：下一次 `create` 失败（能力仍在）。
    pub fn script_create_failure(&self) {
        self.state.create_fails.store(true, Ordering::SeqCst);
    }
}

impl SubagentWorkspacePort for FakeWorkspace {
    /// 按构造时的能力回答。
    fn is_available(&self) -> bool {
        self.state.available
    }

    /// 记录一次建立并返回按会话标识派生的路径与分支；能力缺席或脚本化失败时按内部错误拒绝。
    fn create<'a>(
        &'a self,
        session_id: &'a SessionId,
    ) -> BoxFuture<'a, Result<WorkspaceLease, SubagentError>> {
        Box::pin(async move {
            if !self.state.available {
                return Err(SubagentError::Internal {
                    detail: "isolation workspaces are unavailable in this host".to_owned(),
                });
            }
            if self.state.create_fails.load(Ordering::SeqCst) {
                return Err(SubagentError::Internal {
                    detail: "the isolation worktree could not be created: git".to_owned(),
                });
            }
            self.state
                .creations
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .push(session_id.clone());
            Ok(WorkspaceLease {
                session_id: session_id.clone(),
                path: std::env::temp_dir()
                    .join("codeagent-isolation-worktrees")
                    .join(session_id.as_str()),
                branch: format!("agent/{}", session_id.as_str()),
            })
        })
    }

    /// 记录一次收尾；替身按“无未提交变更”回答 `Removed`（有变更保留的分支由适配器测试覆盖）。
    fn release<'a>(
        &'a self,
        lease: &'a WorkspaceLease,
    ) -> BoxFuture<'a, Result<WorkspaceRelease, SubagentError>> {
        Box::pin(async move {
            self.state
                .releases
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .push(lease.session_id.clone());
            Ok(WorkspaceRelease::Removed)
        })
    }
}
