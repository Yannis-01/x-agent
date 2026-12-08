//! 冒烟可执行体自带的上游服务内存实现（仅用于手工冒烟）。
//!
//! 这些类型只服务 [`coordination_smoke`](super) 的一次手工运行，**不是**产品代码，也不复用
//! `tests/support`：冒烟工具随插件 crate 一起编译，若引用只存在于 `[dev-dependencies]` 的
//! 测试夹具，就得把那些依赖搬进 `[dependencies]`，产品依赖图会因此变脏。
//!
//! 每个实现只覆盖冒烟链路真正会走到的那部分契约；其余方法一律返回契约里的稳定"不可用"错误
//! （`Unavailable` / `Closed` / `Internal`），不用 `unimplemented!()`：冒烟的价值在于用真实
//! 链路跑通，一旦有方法不该被调用却真的被调用，报告里会得到一条可读的失败，而不是进程中止。
//! 未实现方法用本模块顶部的几个小宏成批生成，方法语义以各自 trait 的文档为准；每个类型的
//! 文档说明了它实现了哪一块契约子集。
//!
//! # 工具运行时只是"部分上游"
//!
//! [`SmokeToolRuntime`] 有意只代替真实工具运行时的一部分：`prepare` 不做真实实现的
//! policy/scope/capability 预检，也不跑定义的 `validate_input`、guards、rewrites、before/after
//! 扩展，`register` 也不调用 `definition.validate()`。这是有意的取舍——被测插件不安装任何工具
//! 策略、守卫或重写，冒烟配置里也没有审批询问，因此这些省略**不改变被观察到的行为**；换一个
//! 装有策略或重写的宿主，这个替身就不够用了。`invoke` 仍然经过"运行时 → 定义 → 执行体"，而
//! 工具结果也仍按定义自己的描述器物化，所以冒烟断言的调用链是真实的。

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use agent_runtime_contracts::execution_and_scheduling::{
    AbortDisposition, AbortReceipt, AgentError, AgentSnapshot, AgentState, AgentStatus,
    LoopOutcome, LoopStatus, RunAgentReceipt, RunAgentRequest, RunDisposition, RunId, RunReport,
    RuntimeLifecycle, ShutdownMode, SubmissionId, SubmissionOutcome, SubmissionReport,
    UsageSummary, VisibilityStatus,
};
use agent_runtime_contracts::services::execution_and_scheduling::{
    AgentRuntimeApi, AgentRuntimeService,
};
use configuration_and_feature_flags_contracts::{
    FeatureAttributes, FeatureEvaluation, FeatureFlagBackend, FeatureFlagSdk, FeatureSource,
};
use context_management_contracts::BoxFuture;
use context_management_contracts::session::service::{SessionMetaService, SessionService};
use context_management_contracts::session::session_meta::{
    DeleteSessionMetaParams, META_PROJECTION_VERSION, MetaChangedEntry, MetaError, MetaKey,
    MetaReceipt, MetaSnapshot, MetaValue, SessionMetaApi, SessionMetaLifecycle,
    SetSessionMetaParams,
};
use context_management_contracts::session::{
    AppendMessageError, CloseReport, CreateSessionParams, CrossProjectResumeResult,
    DeleteMessageError, ExportResponse, InsertMessageError, ListSessionsParams, Message, MessageId,
    MessageRange, MessageRevision, MessageView, ReplaceMessageError, ResetMessagesError,
    RewindMessageError, SessionApi, SessionContext, SessionError, SessionHandle, SessionInfo,
    SessionLogEntry, SessionResponse,
};
use context_management_contracts::transcript::AppendReceipt;
use context_management_contracts::transcript::transcript::MetadataEventSource;
use core_contracts::{CancellationToken, SessionId};
use fs_contracts::{
    FileStore, FileSystemService, FsDeleteOutcome, FsDirEntry, FsEditOutcome, FsEditRequest,
    FsEntryType, FsError, FsErrorCode, FsFuture, FsMoveOptions, FsMoveOutcome, FsMutationGuard,
    FsPatchHunk, FsPathStat, FsStat, FsTarget, FsTargetKey, FsTextRead, FsTextStream, FsVersion,
    FsWatchCallback, FsWatchHandle, FsWriteIntent, FsWriteOperation, FsWriteOutcome, Url,
};
use serde_json::Value;
use storage_contracts::services::StorageService;
use storage_contracts::storage::{
    DatabaseHandle, DatabaseOpener, FileBackend, JsonlBackend, JsonlRepairReport, StorageError,
    StorageFuture, StorageStage,
};
use subagent_management_contracts::{
    AgentCatalogError, AgentConfig, AgentDefinition, AgentFields, AgentMode, AgentProvider,
    AgentProviderId, AgentSource, SubagentCatalogBackend, SubagentCatalogService,
};
use tool_execution_contracts::{
    ScopeKey, ToolAccessPolicy, ToolAfterBinding, ToolAfterRegistration, ToolAskBinding,
    ToolAskRegistration, ToolBeforeBinding, ToolBeforeRegistration, ToolBodyOutput, ToolCall,
    ToolCallContext, ToolCatalog, ToolDefinition, ToolExecution, ToolExecutionBinding,
    ToolExecutionFeedback, ToolExecutionMode, ToolExecutionRegistration, ToolGateway,
    ToolGuardBinding, ToolGuardRegistration, ToolInfo, ToolInputRewriteBinding,
    ToolInputRewriteRegistration, ToolInvocationResult, ToolName, ToolOutcome, ToolPreparation,
    ToolPreparationFuture, ToolPreparedCall, ToolPreparedData, ToolRegistration,
    ToolRegistrationOptions, ToolRegistrationOwner, ToolRuntimeBackend, ToolRuntimeError,
    ToolRuntimeFuture, ToolRuntimeService, ToolSchemaQuery, ToolSchemaSnapshot, ToolSourceId,
};

/// 生成返回装箱 future 的不可用方法；每个方法在 trait 里都返回 `Result`。
macro_rules! boxed_error {
    ($error:expr; $( fn $name:ident $(<$lt:lifetime>)? ($($arg:tt)*) -> $ret:ty ),* $(,)?) => {
        $(
            fn $name $(<$lt>)? ($($arg)*) -> $ret {
                Box::pin(async { Err($error) })
            }
        )*
    };
}

/// 生成同步返回不可用错误的方法。
macro_rules! sync_error {
    ($error:expr; $( fn $name:ident $(<$lt:lifetime>)? ($($arg:tt)*) -> $ret:ty ),* $(,)?) => {
        $(
            fn $name $(<$lt>)? ($($arg)*) -> $ret {
                Err($error)
            }
        )*
    };
}

/// 生成"冒烟用不到的文件系统能力"方法。
macro_rules! fs_unsupported {
    ($( fn $name:ident $(<$lt:lifetime>)? ($($arg:tt)*) -> $ret:ty ),* $(,)?) => {
        $(
            fn $name $(<$lt>)? ($($arg)*) -> $ret {
                unsupported_fs("this filesystem operation is outside the smoke harness")
            }
        )*
    };
}

/// 生成"冒烟用不到的存储能力"方法。
macro_rules! storage_closed {
    ($( fn $name:ident $(<$lt:lifetime>)? ($($arg:tt)*) -> $ret:ty ),* $(,)?) => {
        $(
            fn $name $(<$lt>)? ($($arg)*) -> $ret {
                Box::pin(async { Err(StorageError::Closed) })
            }
        )*
    };
}

/// 把工具运行时后端包装成装配要的服务句柄。
pub fn tool_runtime_service(runtime: SmokeToolRuntime) -> Arc<ToolRuntimeService> {
    Arc::new(ToolRuntimeService::new(Arc::new(runtime)))
}

/// 把代理运行时后端包装成装配要的服务句柄。
pub fn agent_runtime_service(runtime: SmokeAgentRuntime) -> Arc<AgentRuntimeService> {
    Arc::new(AgentRuntimeService {
        api: Box::new(runtime),
    })
}

/// 把会话后端包装成装配要的服务句柄。
pub fn session_service(session: SmokeSession) -> Arc<SessionService> {
    Arc::new(SessionService {
        api: Box::new(session),
    })
}

/// 把会话元数据后端包装成装配要的服务句柄；api 与 lifecycle 共用同一份状态。
pub fn session_meta_service(meta: SmokeSessionMeta) -> Arc<SessionMetaService> {
    Arc::new(SessionMetaService {
        api: Box::new(meta.clone()),
        lifecycle: Box::new(meta),
    })
}

/// 把定义目录后端包装成装配要的服务句柄。
pub fn catalogue_service(catalog: SmokeCatalog) -> Arc<SubagentCatalogService> {
    Arc::new(SubagentCatalogService::new(catalog))
}

/// 把直连磁盘的文件系统后端包装成装配要的服务句柄。
pub fn file_system_service(store: SmokeFileStore) -> Arc<FileSystemService> {
    Arc::new(FileSystemService::new(store))
}

/// 把直连磁盘的存储后端包装成装配要的服务句柄。
pub fn storage_service(storage: SmokeStorage) -> Arc<StorageService> {
    Arc::new(StorageService::new(
        Arc::new(storage.clone()),
        Arc::new(storage.clone()),
        Arc::new(storage),
    ))
}

/// 把特性开关后端包装成装配要的服务句柄。
pub fn feature_flags_service(flags: SmokeFeatureFlags) -> Arc<FeatureFlagSdk> {
    Arc::new(FeatureFlagSdk::new(Arc::new(flags)))
}

/// 内存代理运行时：记录受理过的请求，给出"立即完成"的终态。
#[derive(Clone, Default)]
pub struct SmokeAgentRuntime {
    /// 共享状态；克隆只复制这个 `Arc`。
    state: Arc<AgentRuntimeState>,
}

/// 替身的共享状态。
#[derive(Default)]
struct AgentRuntimeState {
    /// 提交标识 → 该提交的输入正文；等待终态时用它拼回复。
    submissions: Mutex<HashMap<SubmissionId, String>>,
    /// 受理计数：用来生成提交标识。
    accepted: AtomicU64,
    /// 已受理的请求，按受理顺序；冒烟只打印条数。
    requests: Mutex<Vec<RunAgentRequest>>,
}

impl SmokeAgentRuntime {
    /// 已受理的请求条数（成员首轮 + 结算后的 leader 唤醒 + 同步子代理）。
    pub fn request_count(&self) -> usize {
        self.state
            .requests
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .len()
    }

    /// 某个会话被受理的请求条数。
    ///
    /// 冒烟按**会话**分别计数：成员首轮落在成员会话上，唤醒落在 leader 会话上，同步子代理落在
    /// 它自己的子会话上。把三者混成一个总数正是过去那个假阳性的来源。
    pub fn request_count_for(&self, session: &SessionId) -> usize {
        self.state
            .requests
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .iter()
            .filter(|request| request.session_id == *session)
            .count()
    }

    /// 对某个会话的唤醒条数：`steer == Some(true)` 的 `run_agent` 才算唤醒。
    ///
    /// 唤醒是"对空闲 leader 的插队提交"，与成员的普通首轮（`steer = None`）在请求形状上就不同，
    /// 因此它可以按会话 + `steer` 精确断言。
    pub fn wake_count(&self, session: &SessionId) -> usize {
        self.state
            .requests
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .iter()
            .filter(|request| request.session_id == *session && request.steer == Some(true))
            .count()
    }
}

impl AgentRuntimeApi for SmokeAgentRuntime {
    fn run_agent<'a>(
        &'a self,
        request: RunAgentRequest,
    ) -> BoxFuture<'a, Result<RunAgentReceipt, AgentError>> {
        Box::pin(async move {
            let index = self.state.accepted.fetch_add(1, Ordering::SeqCst);
            let submission_id = SubmissionId::from(format!("smoke-submission-{index}"));
            self.state
                .submissions
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .insert(submission_id.clone(), request.prompt.text.clone());
            self.state
                .requests
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .push(request);
            Ok(RunAgentReceipt {
                submission_id,
                instance_id: Default::default(),
                disposition: RunDisposition::Started {
                    run_id: RunId::default(),
                },
            })
        })
    }
    fn wait_submission<'a>(
        &'a self,
        _session_id: &'a SessionId,
        submission_id: &'a SubmissionId,
    ) -> BoxFuture<'a, Result<SubmissionReport, AgentError>> {
        Box::pin(async move {
            let prompt = self
                .state
                .submissions
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .get(submission_id)
                .cloned()
                .ok_or(AgentError::NotFound)?;
            let report = RunReport {
                run_id: RunId::default(),
                outcome: LoopOutcome::Completed,
                reply: Some(format!("smoke reply: {prompt}")),
                stop_reason: None,
                turn_count: 1,
                usage: UsageSummary {
                    tool_calls: 1,
                    ..UsageSummary::default()
                },
                safe_exit: true,
                errors: Vec::new(),
            };
            Ok(SubmissionReport {
                submission_id: submission_id.clone(),
                run_id: Some(RunId::default()),
                outcome: SubmissionOutcome::Executed(report),
                abort_requested: false,
                errors: Vec::new(),
            })
        })
    }
    fn status(&self, _session_id: &SessionId) -> Result<AgentSnapshot, AgentError> {
        Ok(AgentSnapshot {
            identity: Default::default(),
            agent_state: AgentState {
                status: VisibilityStatus::Idle,
                loop_status: LoopStatus::Idle,
                agent_status: AgentStatus::Idle,
            },
            interactive: true,
        })
    }
    fn abort<'a>(
        &'a self,
        _session_id: &'a SessionId,
    ) -> BoxFuture<'a, Result<AbortReceipt, AgentError>> {
        Box::pin(async move {
            Ok(AbortReceipt {
                instance_id: Default::default(),
                run_id: None,
                disposition: AbortDisposition::Accepted,
            })
        })
    }
    fn dispose<'a>(&'a self, _session_id: &'a SessionId) -> BoxFuture<'a, Result<(), AgentError>> {
        Box::pin(async { Ok(()) })
    }
    fn lifecycle(&self) -> RuntimeLifecycle {
        RuntimeLifecycle::Open
    }
    sync_error!(AgentError::SessionUnavailable;
        fn list(&self) -> Result<Vec<AgentSnapshot>, AgentError>,
    );
    boxed_error!(AgentError::SessionUnavailable;
        fn shutdown<'a>(&'a self, _mode: ShutdownMode) -> BoxFuture<'a, Result<(), AgentError>>,
    );
}

/// 内存会话服务：建会话、打开会话、关闭会话；其余操作一律报不可用。
#[derive(Clone, Default)]
pub struct SmokeSession {
    /// 共享状态；克隆只复制这个 `Arc`。
    state: Arc<SessionState>,
}

/// 替身的共享状态。
#[derive(Default)]
struct SessionState {
    /// 已登记的会话上下文。
    sessions: Mutex<HashMap<SessionId, SessionContext>>,
    /// 自增编号：只用于未显式给出会话标识的调用。
    next: AtomicU64,
}

impl SessionApi for SmokeSession {
    fn create_session(
        &self,
        params: CreateSessionParams,
    ) -> BoxFuture<'_, Result<SessionHandle, SessionError>> {
        Box::pin(async move {
            let session_id = params.session_id.clone().unwrap_or_else(|| {
                let index = self.state.next.fetch_add(1, Ordering::SeqCst);
                SessionId::from(format!("smoke-session-{index}"))
            });
            let cwd = params.cwd.clone().unwrap_or_default();
            let context = SessionContext {
                session_id: session_id.clone(),
                cwd: cwd.clone(),
                original_cwd: cwd.clone(),
                session_project_dir: cwd,
                parent_session_id: params.parent_session_id.clone(),
            };
            let mut sessions = self
                .state
                .sessions
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if sessions.contains_key(&session_id) {
                return Err(SessionError::AlreadyExists);
            }
            sessions.insert(session_id, context.clone());
            Ok(SessionHandle {
                context,
                generation: 1,
            })
        })
    }
    fn open_session<'a>(
        &'a self,
        session_id: &'a SessionId,
        _cwd: Option<PathBuf>,
    ) -> BoxFuture<'a, Result<SessionHandle, SessionError>> {
        Box::pin(async move {
            let sessions = self
                .state
                .sessions
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let context = sessions
                .get(session_id)
                .cloned()
                .ok_or(SessionError::NotFound)?;
            Ok(SessionHandle {
                context,
                generation: 1,
            })
        })
    }
    fn get_cwd(&self, session_id: &SessionId) -> Result<PathBuf, SessionError> {
        self.state
            .sessions
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(session_id)
            .map(|context| context.cwd.clone())
            .ok_or(SessionError::NotFound)
    }
    fn close_session<'a>(
        &'a self,
        session_id: &'a SessionId,
    ) -> BoxFuture<'a, Result<CloseReport, SessionError>> {
        Box::pin(async move {
            self.state
                .sessions
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .remove(session_id)
                .ok_or(SessionError::NotFound)?;
            Ok(CloseReport {
                hooks_elapsed: None,
                mcp_disconnect_failures: Vec::new(),
                skipped_resources: Vec::new(),
                disposed: true,
            })
        })
    }
    fn delete_session<'a>(
        &'a self,
        session_id: &'a SessionId,
    ) -> BoxFuture<'a, Result<(), SessionError>> {
        Box::pin(async move {
            self.state
                .sessions
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .remove(session_id)
                .map(|_| ())
                .ok_or(SessionError::NotFound)
        })
    }
    sync_error!(SessionError::Internal("the working directory is fixed in the smoke harness".to_owned());
        fn change_cwd(&self, _session_id: &SessionId, _target_dir: PathBuf) -> Result<PathBuf, SessionError>,
        fn check_cross_project_resume(&self, _session_id: &SessionId, _new_cwd: &Path) -> Result<CrossProjectResumeResult, SessionError>,
        fn get_session_messages(&self, _session_id: &SessionId, _revision: Option<&MessageRevision>) -> Result<MessageView, SessionError>,
    );
    boxed_error!(unavailable_session("listing sessions");
        fn list_sessions(&self, _params: ListSessionsParams) -> BoxFuture<'_, Result<Vec<SessionResponse>, SessionError>>,
    );
    boxed_error!(unavailable_session("reading session details");
        fn get_session<'a>(&'a self, _session_id: &'a SessionId) -> BoxFuture<'a, Result<SessionResponse, SessionError>>,
    );
    boxed_error!(unavailable_session("searching sessions");
        fn agentic_session_search<'a>(&'a self, _query: &'a str, _logs: &'a [SessionLogEntry], _signal: Option<CancellationToken>) -> BoxFuture<'a, Result<Vec<SessionLogEntry>, SessionError>>,
    );
    boxed_error!(unavailable_session("exporting a session");
        fn export_session<'a>(&'a self, _session_id: &'a SessionId, _filename: Option<&'a str>) -> BoxFuture<'a, Result<ExportResponse, SessionError>>,
    );
    boxed_error!(AppendMessageError::Write(message_write_error());
        fn append_message<'a>(&'a self, _session_id: &'a SessionId, _message: Message, _expected_revision: Option<MessageRevision>) -> BoxFuture<'a, Result<AppendReceipt, AppendMessageError>>,
    );
    boxed_error!(ReplaceMessageError::Write(message_write_error());
        fn replace_message<'a>(&'a self, _session_id: &'a SessionId, _range: MessageRange, _messages: Vec<Message>, _expected_revision: Option<MessageRevision>) -> BoxFuture<'a, Result<AppendReceipt, ReplaceMessageError>>,
    );
    boxed_error!(InsertMessageError::Write(message_write_error());
        fn insert_message<'a>(&'a self, _session_id: &'a SessionId, _before_message_id: Option<MessageId>, _messages: Vec<Message>, _expected_revision: Option<MessageRevision>) -> BoxFuture<'a, Result<AppendReceipt, InsertMessageError>>,
    );
    boxed_error!(DeleteMessageError::Write(message_write_error());
        fn delete_message<'a>(&'a self, _session_id: &'a SessionId, _range: MessageRange, _expected_revision: Option<MessageRevision>) -> BoxFuture<'a, Result<AppendReceipt, DeleteMessageError>>,
    );
    boxed_error!(RewindMessageError::Write(message_write_error());
        fn rewind_message<'a>(&'a self, _session_id: &'a SessionId, _message_id: MessageId, _expected_revision: Option<MessageRevision>) -> BoxFuture<'a, Result<AppendReceipt, RewindMessageError>>,
    );
    boxed_error!(ResetMessagesError(message_write_error());
        fn reset_messages<'a>(&'a self, _session_id: &'a SessionId) -> BoxFuture<'a, Result<SessionInfo, ResetMessagesError>>,
    );
}

/// 会话桩的固定不可用错误。
fn unavailable_session(what: &str) -> SessionError {
    SessionError::Internal(format!("{what} is outside the smoke harness"))
}

/// 消息写入桩的固定不可用错误。
fn message_write_error() -> context_management_contracts::session::MessageWriteError {
    context_management_contracts::session::MessageWriteError::Internal(
        "session messages are outside the smoke harness".to_owned(),
    )
}

/// 会话元数据内存替身：会话标识 →（`(plugin_name, name)` → 值）。
#[derive(Clone, Default)]
pub struct SmokeSessionMeta {
    /// 共享状态；克隆只复制这个 `Arc`。
    state: Arc<MetaState>,
}

/// 替身的共享状态。
#[derive(Default)]
struct MetaState {
    /// 每会话的元数据投影。
    metas: Mutex<HashMap<SessionId, MetaSnapshot>>,
}

impl SmokeSessionMeta {
    /// 读一项元数据；不存在返回 `None`。
    pub fn get(&self, session_id: &SessionId, plugin_name: &str, name: &str) -> Option<MetaValue> {
        let key: MetaKey = (plugin_name.to_owned(), name.to_owned());
        self.state
            .metas
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(session_id)
            .and_then(|metas| metas.get(&key))
            .cloned()
    }
    /// 在锁内读改写一份投影，避免每个调用点重复取锁。
    fn with<R>(&self, update: impl FnOnce(&mut HashMap<SessionId, MetaSnapshot>) -> R) -> R {
        update(
            &mut self
                .state
                .metas
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()),
        )
    }
    /// 一次写入/删除的回执：修订号取投影长度，变更项与提交后快照由调用方给出。
    fn receipt(
        session_id: SessionId,
        plugin_name: String,
        name: String,
        value: Option<MetaValue>,
        source: MetadataEventSource,
        snapshot: MetaSnapshot,
    ) -> MetaReceipt {
        let revision = snapshot.len() as u64;
        MetaReceipt {
            session_id,
            transcript_revision: revision,
            metadata_projection_revision: revision,
            projection_version: META_PROJECTION_VERSION,
            changed_entries: vec![MetaChangedEntry {
                plugin_name,
                name,
                value,
                source,
                transcript_revision: revision,
                metadata_projection_revision: revision,
            }],
            effective_snapshot: snapshot,
        }
    }
}

impl SessionMetaApi for SmokeSessionMeta {
    fn set_session_meta<'a>(
        &'a self,
        params: SetSessionMetaParams,
    ) -> BoxFuture<'a, Result<MetaReceipt, MetaError>> {
        Box::pin(async move {
            let key: MetaKey = (params.plugin_name.clone(), params.name.clone());
            let snapshot = self.with(|metas| {
                let session = metas.entry(params.session_id.clone()).or_default();
                session.insert(key, params.value.clone());
                session.clone()
            });
            Ok(Self::receipt(
                params.session_id,
                params.plugin_name,
                params.name,
                Some(params.value),
                MetadataEventSource::Set,
                snapshot,
            ))
        })
    }
    fn get_session_meta<'a>(
        &'a self,
        session_id: &'a SessionId,
        plugin_name: &'a str,
        name: &'a str,
    ) -> BoxFuture<'a, Result<Option<MetaValue>, MetaError>> {
        Box::pin(async move { Ok(self.get(session_id, plugin_name, name)) })
    }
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
    fn delete_session_meta_key<'a>(
        &'a self,
        params: DeleteSessionMetaParams,
    ) -> BoxFuture<'a, Result<MetaReceipt, MetaError>> {
        Box::pin(async move {
            let key: MetaKey = (params.plugin_name.clone(), params.name.clone());
            let snapshot = self.with(|metas| {
                let session = metas.entry(params.session_id.clone()).or_default();
                session.remove(&key);
                session.clone()
            });
            Ok(Self::receipt(
                params.session_id,
                params.plugin_name,
                params.name,
                None,
                MetadataEventSource::Delete,
                snapshot,
            ))
        })
    }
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

impl SessionMetaLifecycle for SmokeSessionMeta {
    fn session_opened(&self, _session_id: &SessionId) -> u64 {
        1
    }
    fn begin_closing(&self, _session_id: &SessionId) -> Option<u64> {
        Some(1)
    }
    fn finish_closing<'a>(
        &'a self,
        _session_id: &'a SessionId,
        _generation: u64,
    ) -> BoxFuture<'a, ()> {
        Box::pin(async {})
    }
}

/// 定义目录内存替身：一张只有 `reviewer` 的只读表。
#[derive(Clone)]
pub struct SmokeCatalog {
    /// 按名称索引的定义表。
    definitions: BTreeMap<String, AgentDefinition>,
}

impl Default for SmokeCatalog {
    fn default() -> Self {
        Self::new()
    }
}

impl SmokeCatalog {
    /// 构造默认表：只有模式为 `Subagent` 的 `reviewer`。
    pub fn new() -> Self {
        Self {
            definitions: BTreeMap::from([("reviewer".to_owned(), reviewer_definition())]),
        }
    }
}

impl SubagentCatalogBackend for SmokeCatalog {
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
    fn register_provider(&self, _provider: Arc<dyn AgentProvider>) -> AgentProviderId {
        0
    }
    fn unregister_provider(&self, _id: AgentProviderId) {}
    sync_error!(AgentCatalogError::Unsupported("the smoke catalogue is read-only".to_owned());
        fn create(&self, _source: AgentSource, _name: &str, _fields: &AgentFields) -> Result<AgentDefinition, AgentCatalogError>,
        fn update(&self, _source: AgentSource, _name: &str, _fields: &AgentFields) -> Result<AgentDefinition, AgentCatalogError>,
        fn remove(&self, _source: AgentSource, _name: &str) -> Result<AgentDefinition, AgentCatalogError>,
    );
}

/// `reviewer` 定义：只显式声明模式，其余字段保持缺省（继承宿主默认）。
fn reviewer_definition() -> AgentDefinition {
    AgentDefinition {
        name: "reviewer".to_owned(),
        description: "Reviews changes".to_owned(),
        source: AgentSource::Project,
        path: String::new(),
        system_prompt: "You review changes.".to_owned(),
        config: AgentConfig {
            mode: AgentMode::Subagent,
            ..AgentConfig::default()
        },
    }
}

/// 一条已受理的工具登记。
struct RegisteredTool {
    /// 注册名。
    name: ToolName,
    /// 授权范围。
    scope: ScopeKey,
    /// 定义本身：调用时由替身按它执行。
    definition: ToolDefinition,
    /// 登记时给出的 owner。
    owner: ToolRegistrationOwner,
    /// 来源标识。
    source: ToolSourceId,
    /// 登记时 `options.enabled` 的取值。
    enabled: bool,
    /// 登记编号。
    generation: u64,
}

/// 工具运行时替身的共享状态。
#[derive(Default)]
struct ToolRuntimeState {
    /// 在册的工具，按登记顺序。
    registrations: Vec<RegisteredTool>,
    /// 全部登记过的工具名，按登记顺序（注销后仍保留）。
    registered: Vec<String>,
    /// 已准备、尚未调用的执行，按调用标识索引。
    preparations: BTreeMap<String, ToolExecution>,
    /// 被调用过的工具名，按调用顺序。
    invoked: Vec<String>,
    /// 下一代登记编号。
    next_generation: u64,
}

/// 工具运行时内存后端：登记、注销、排空、准备与调用。
#[derive(Clone, Default)]
pub struct SmokeToolRuntime {
    /// 共享状态；克隆只复制这个 `Arc`。
    state: Arc<Mutex<ToolRuntimeState>>,
}

impl SmokeToolRuntime {
    /// 取共享状态；`Mutex` 中毒时沿用内部数据。
    fn locked(&self) -> std::sync::MutexGuard<'_, ToolRuntimeState> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
    /// 全部登记过的工具名，按登记顺序（注销后仍保留）。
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
    /// 在册登记是否全部启用（空表返回 `true`）；禁用登记会让模型侧看不到工具，属于静默降级。
    pub fn all_enabled(&self) -> bool {
        self.locked().registrations.iter().all(|tool| tool.enabled)
    }
    /// 按名称取一份定义的克隆；不在册返回 `NotFound`。
    fn definition_by_name(&self, name: &ToolName) -> Result<ToolDefinition, ToolRuntimeError> {
        self.locked()
            .registrations
            .iter()
            .find(|tool| tool.name == *name)
            .map(|tool| tool.definition.clone())
            .ok_or_else(|| ToolRuntimeError::NotFound { name: name.clone() })
    }
    /// 按名称造一份展示信息；不在册返回 `None`。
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
}

impl ToolCatalog for SmokeToolRuntime {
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
    fn unregister(&self, registration: &ToolRegistration) -> Result<bool, ToolRuntimeError> {
        let mut state = self.locked();
        let before = state.registrations.len();
        state
            .registrations
            .retain(|tool| tool.name != *registration.name());
        Ok(state.registrations.len() != before)
    }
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
    sync_error!(ToolRuntimeError::Unavailable;
        fn schemas(&self, _query: &ToolSchemaQuery) -> Result<ToolSchemaSnapshot, ToolRuntimeError>,
    );
}

impl ToolGateway for SmokeToolRuntime {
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
            let data = Arc::new(ToolPreparedData::new(
                call.clone(),
                arguments,
                context,
                Arc::new(info),
                mode,
            ));
            let execution =
                ToolExecution::new((*data).clone(), ToolExecutionFeedback::new(|_| Ok(())));
            self.locked()
                .preparations
                .insert(call.call_id.as_str().to_owned(), execution);
            Ok(ToolPreparation::Ready(ToolPreparedCall::new(
                data,
                call.call_id.as_str().to_owned(),
            )))
        })
    }
    fn execution_mode(
        &self,
        prepared: &ToolPreparedCall,
    ) -> Result<ToolExecutionMode, ToolRuntimeError> {
        let call = prepared.data().call();
        let definition = self.definition_by_name(&call.name)?;
        Ok(definition.execution_mode(prepared.data().effective_arguments()))
    }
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
            self.locked().invoked.push(call.name.as_str().to_owned());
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
                tool_execution_contracts::ToolExecutionState::Returned,
            )))
        })
    }
    boxed_error!(ToolRuntimeError::Unavailable;
        fn reject<'a>(&'a self, _call: ToolCall, _context: ToolCallContext, _error: ToolRuntimeError) -> ToolRuntimeFuture<'a, Arc<ToolInvocationResult>>,
    );
}

impl ToolRuntimeBackend for SmokeToolRuntime {
    fn drain_registration<'a>(
        &'a self,
        _registration: &'a ToolRegistration,
    ) -> ToolRuntimeFuture<'a, ()> {
        Box::pin(async { Ok(()) })
    }
    sync_error!(ToolRuntimeError::Unavailable;
        fn register_guard(&self, _binding: ToolGuardBinding) -> Result<ToolGuardRegistration, ToolRuntimeError>,
        fn unregister_guard(&self, _registration: &ToolGuardRegistration) -> Result<bool, ToolRuntimeError>,
        fn register_after(&self, _binding: ToolAfterBinding) -> Result<ToolAfterRegistration, ToolRuntimeError>,
        fn unregister_after(&self, _registration: &ToolAfterRegistration) -> Result<bool, ToolRuntimeError>,
        fn register_rewrite(&self, _binding: ToolInputRewriteBinding) -> Result<ToolInputRewriteRegistration, ToolRuntimeError>,
        fn unregister_rewrite(&self, _registration: &ToolInputRewriteRegistration) -> Result<bool, ToolRuntimeError>,
        fn register_execution(&self, _binding: ToolExecutionBinding) -> Result<ToolExecutionRegistration, ToolRuntimeError>,
        fn unregister_execution(&self, _registration: &ToolExecutionRegistration) -> Result<bool, ToolRuntimeError>,
        fn register_ask(&self, _binding: ToolAskBinding) -> Result<ToolAskRegistration, ToolRuntimeError>,
        fn unregister_ask(&self, _registration: &ToolAskRegistration) -> Result<bool, ToolRuntimeError>,
        fn register_before(&self, _binding: ToolBeforeBinding) -> Result<ToolBeforeRegistration, ToolRuntimeError>,
        fn unregister_before(&self, _registration: &ToolBeforeRegistration) -> Result<bool, ToolRuntimeError>,
    );
    boxed_error!(ToolRuntimeError::Unavailable;
        fn drain_after<'a>(&'a self, _registration: &'a ToolAfterRegistration) -> ToolRuntimeFuture<'a, ()>,
        fn drain_execution<'a>(&'a self, _registration: &'a ToolExecutionRegistration) -> ToolRuntimeFuture<'a, ()>,
    );
}

/// 直连冒烟临时目录的文件系统后端。
///
/// 所有路径都由团队层以绝对路径给出；`resolve` 在调用方没有提供 `cwd` 时以临时目录为基准，
/// 与"临时目录就是这次冒烟的工作目录"一致。
#[derive(Clone)]
pub struct SmokeFileStore {
    /// 相对路径的基准目录（冒烟临时目录）。
    root: PathBuf,
    /// 每个路径的写代数；用来合成 `FsVersion`。
    generations: Arc<Mutex<BTreeMap<PathBuf, u64>>>,
}

impl SmokeFileStore {
    /// 用基准目录构造文件系统后端。
    pub fn new(root: PathBuf) -> Self {
        Self {
            root,
            generations: Arc::default(),
        }
    }
    /// 观察一个路径的版本；不存在返回 `None`。
    fn version_of(&self, path: &Path) -> Result<Option<FsVersion>, FsError> {
        let metadata = match std::fs::metadata(path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(io_error(error)),
        };
        let generation = self
            .generations
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(path)
            .copied()
            .unwrap_or(0);
        Ok(Some(FsVersion::new(format!(
            "{generation}:{}",
            metadata.len()
        ))))
    }
    /// 递增一个路径的写代数，让下一次读到的版本与旧值不同。
    fn bump_generation(&self, path: &Path) {
        let mut generations = self
            .generations
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let generation = generations.entry(path.to_path_buf()).or_insert(0);
        *generation = generation.saturating_add(1);
    }
}

/// 把 `io::Error` 压成契约错误；文案固定，不带路径。
fn io_error(error: std::io::Error) -> FsError {
    FsError::with_cause(
        FsErrorCode::IoError,
        "the smoke filesystem could not complete the operation",
        error,
    )
}

/// 冒烟链路用不到的文件系统能力：返回契约里的稳定不可用错误。
fn unsupported_fs<'a, T: Send + 'a>(what: &'static str) -> FsFuture<'a, T> {
    Box::pin(async move { Err(FsError::new(FsErrorCode::Unavailable, what)) })
}

/// 已取消的调用直接返回契约错误。
fn check_signal(signal: &CancellationToken) -> Result<(), FsError> {
    (!signal.is_cancelled())
        .then_some(())
        .ok_or_else(|| FsError::new(FsErrorCode::Aborted, "cancelled"))
}

impl FileStore for SmokeFileStore {
    fn process_path(&self, target: &FsTarget) -> PathBuf {
        target.key().as_path().to_owned()
    }
    fn process_path_from_host_path(&self, host_path: &Path) -> Option<PathBuf> {
        host_path.is_absolute().then(|| host_path.to_owned())
    }
    fn file_url(&self, target: &FsTarget) -> Result<Url, FsError> {
        Url::from_file_path(self.process_path(target))
            .map_err(|()| FsError::new(FsErrorCode::IoError, "invalid file URL"))
    }
    fn contains(&self, parent: &FsTarget, child: &FsTarget) -> bool {
        child.key().as_path().starts_with(parent.key().as_path())
    }
    fn list_dir<'a>(
        &'a self,
        target: &'a FsTarget,
        signal: &'a CancellationToken,
    ) -> FsFuture<'a, Vec<FsDirEntry>> {
        Box::pin(async move {
            check_signal(signal)?;
            let reader = match std::fs::read_dir(self.process_path(target)) {
                Ok(reader) => reader,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    return Err(FsError::new(FsErrorCode::NotFound, "not found"));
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
    fn delete_file<'a>(
        &'a self,
        target: &'a FsTarget,
        _guard: FsMutationGuard,
        signal: &'a CancellationToken,
    ) -> FsFuture<'a, FsDeleteOutcome> {
        Box::pin(async move {
            check_signal(signal)?;
            let path = self.process_path(target);
            std::fs::remove_file(&path).map_err(|error| {
                if error.kind() == std::io::ErrorKind::NotFound {
                    FsError::new(FsErrorCode::NotFound, "not found")
                } else {
                    io_error(error)
                }
            })?;
            self.generations
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .remove(&path);
            Ok(FsDeleteOutcome { before: None })
        })
    }
    fn resolve<'a>(
        &'a self,
        path: &'a Path,
        cwd: Option<&'a Path>,
        signal: &'a CancellationToken,
    ) -> FsFuture<'a, FsTarget> {
        Box::pin(async move {
            check_signal(signal)?;
            let resolved = if path.is_absolute() {
                path.to_path_buf()
            } else {
                cwd.map_or_else(|| self.root.join(path), |cwd| cwd.join(path))
            };
            Ok(FsTarget::new(FsTargetKey::new(resolved.clone()), resolved))
        })
    }
    fn stat<'a>(
        &'a self,
        target: &'a FsTarget,
        signal: &'a CancellationToken,
    ) -> FsFuture<'a, Option<FsStat>> {
        Box::pin(async move {
            check_signal(signal)?;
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
    fn read_text<'a>(
        &'a self,
        target: &'a FsTarget,
        signal: &'a CancellationToken,
    ) -> FsFuture<'a, FsTextRead> {
        Box::pin(async move {
            check_signal(signal)?;
            let path = self.process_path(target);
            let version = self
                .version_of(&path)?
                .ok_or_else(|| FsError::new(FsErrorCode::NotFound, "not found"))?;
            let text = std::fs::read_to_string(&path).map_err(io_error)?;
            Ok(FsTextRead { text, version })
        })
    }
    fn write_text<'a>(
        &'a self,
        target: &'a FsTarget,
        content: &'a str,
        intent: FsWriteIntent,
        signal: &'a CancellationToken,
    ) -> FsFuture<'a, FsWriteOutcome> {
        Box::pin(async move {
            check_signal(signal)?;
            let path = self.process_path(target);
            if let Some(parent) = path.parent()
                && !parent.is_dir()
            {
                return Err(FsError::new(
                    FsErrorCode::NotFound,
                    "missing parent directory",
                ));
            }
            let current = self.version_of(&path)?;
            match (&intent, &current) {
                (FsWriteIntent::CreateIfAbsent, Some(_)) => {
                    return Err(FsError::new(FsErrorCode::AlreadyExists, "exists"));
                }
                (FsWriteIntent::ReplaceIfVersion { version }, Some(current))
                    if version != current =>
                {
                    return Err(FsError::new(FsErrorCode::StaleVersion, "stale version"));
                }
                (FsWriteIntent::ReplaceIfVersion { .. }, None) => {
                    return Err(FsError::new(FsErrorCode::StaleVersion, "missing target"));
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
    fs_unsupported!(
        fn lstat<'a>(&'a self, _path: &'a Path, _cwd: Option<&'a Path>, _signal: &'a CancellationToken) -> FsFuture<'a, Option<FsPathStat>>,
        fn stream_text<'a>(&'a self, _target: &'a FsTarget, _signal: &'a CancellationToken) -> FsFuture<'a, FsTextStream>,
        fn read_byte_range<'a>(&'a self, _target: &'a FsTarget, _offset: u64, _length: u64, _signal: &'a CancellationToken) -> FsFuture<'a, Vec<u8>>,
        fn edit_text<'a>(&'a self, _target: &'a FsTarget, _edit: &'a FsEditRequest, _guard: FsMutationGuard, _signal: &'a CancellationToken) -> FsFuture<'a, FsEditOutcome>,
        fn patch_text<'a>(&'a self, _target: &'a FsTarget, _hunks: &'a [FsPatchHunk], _guard: FsMutationGuard, _signal: &'a CancellationToken) -> FsFuture<'a, FsEditOutcome>,
        fn move_file<'a>(&'a self, _src: &'a FsTarget, _dst: &'a FsTarget, _options: &'a FsMoveOptions, _signal: &'a CancellationToken) -> FsFuture<'a, FsMoveOutcome>,
        fn watch<'a>(&'a self, _target: &'a FsTarget, _changed: FsWatchCallback, _signal: &'a CancellationToken) -> FsFuture<'a, FsWatchHandle>,
        fn read_bytes<'a>(&'a self, _target: &'a FsTarget, _max_bytes: u64, _signal: &'a CancellationToken) -> FsFuture<'a, Vec<u8>>,
    );
}

/// 直连冒烟临时目录的存储后端；JSONL、普通文件与数据库入口共用同一份实现。
#[derive(Clone, Default)]
pub struct SmokeStorage;

impl JsonlBackend for SmokeStorage {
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
    storage_closed!(
        fn flush_jsonl(&self, _path: PathBuf) -> StorageFuture<'_, ()>,
        fn close_jsonl(&self, _path: PathBuf) -> StorageFuture<'_, ()>,
        fn repair_jsonl_tail(&self, _path: PathBuf) -> StorageFuture<'_, JsonlRepairReport>,
    );
}

impl DatabaseOpener for SmokeStorage {
    fn open_database(&self, _path: PathBuf) -> StorageFuture<'_, DatabaseHandle> {
        Box::pin(async { Err(StorageError::Closed) })
    }
}

impl FileBackend for SmokeStorage {
    storage_closed!(
        fn save_file(&self, _path: PathBuf, _data: Vec<u8>) -> StorageFuture<'_, u64>,
        fn read_file(&self, _path: PathBuf, _offset: u64, _limit: usize) -> StorageFuture<'_, Vec<u8>>,
        fn delete_file(&self, _path: PathBuf) -> StorageFuture<'_, ()>,
        fn file_exists(&self, _path: PathBuf) -> StorageFuture<'_, bool>,
    );
}

/// 特性开关内存替身：只回答 `team.enabled = true`，来源 `Force`。
#[derive(Clone)]
pub struct SmokeFeatureFlags {
    /// 版本通道；替身从不发布新版本。
    revisions: tokio::sync::watch::Sender<u64>,
}

impl SmokeFeatureFlags {
    /// 构造一个版本恒为 0 的替身。
    pub fn new() -> Self {
        let (revisions, _receiver) = tokio::sync::watch::channel(0);
        Self { revisions }
    }
}

impl Default for SmokeFeatureFlags {
    fn default() -> Self {
        Self::new()
    }
}

impl FeatureFlagBackend for SmokeFeatureFlags {
    fn evaluate(&self, key: &str, _attributes: &FeatureAttributes) -> Option<FeatureEvaluation> {
        (key == "team.enabled")
            .then(|| FeatureEvaluation::new(Value::Bool(true), FeatureSource::Force))
    }
    fn subscribe(&self) -> tokio::sync::watch::Receiver<u64> {
        self.revisions.subscribe()
    }
}
