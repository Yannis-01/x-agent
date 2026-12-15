//! PR-9 协同消费方夹具（sdv_）：kernel 背书 facade＋脚本模型＋协同执行/团队层。
//!
//! 运行时服务槽由 facade 提供（与装配同形：`Arc<AgentRuntimeService { api: Box }>`），
//! 内核经真实四端口装配＋脚本 ModelPort 驱动；会话、任务运行时与团队持久化用内存
//! 替身。本夹具聚焦 facade 的受理回执、终态投影、台账写回与 AgentOptions 语义，
//! 不重复验证协同插件自身的持久化层（那些由 agent-coordination 的用例覆盖）。
#![allow(dead_code)]

#[path = "kernel_assembly.rs"]
pub mod kernel_assembly;

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use agent_coordination_contracts::AgentCoordinationError;
use agent_coordination_contracts::ports::{
    CancelOrigin, OutputRef, TaskError, TaskHandle, TaskId, TaskProgress, TaskRegistration,
    TaskRegistrationReceipt, TaskRuntimePort, TaskStatus, TaskTerminalResult,
};
use agent_coordination_contracts::subagent::{
    BoxFuture, CallerContext, DispatchInput, SubagentForm, SubagentMetadata,
    SubagentMetadataLocation, SubagentMetadataStore,
};
use agent_coordination_contracts::team::{
    Identity, MailboxEntry, Member, MemberStatus, MembershipPointer, TeamManifest, TeamRole,
};
use agent_runtime_contracts::execution_and_scheduling::{AgentPresenter, ModelRef};
use agent_runtime_contracts::services::execution_and_scheduling::AgentRuntimeService;
use chrono::Utc;
use codeagent_plugin_agent_coordination::GateSettings;
use codeagent_plugin_agent_coordination::subagent::gating::DispatchGate;
use codeagent_plugin_agent_coordination::subagent::result::ResultLayer;
use codeagent_plugin_agent_coordination::subagent::types::DispatchPlan;
use codeagent_plugin_agent_coordination::subagent::{
    BackgroundExecution, BackgroundLedger, ForkExecution, SubagentResults, SyncExecution,
};
use codeagent_plugin_agent_coordination::team::archive::TeamArchive;
use codeagent_plugin_agent_coordination::team::identity::IdentityResolver;
use codeagent_plugin_agent_coordination::team::mailbox::{Mailbox, NewMailboxEntry};
use codeagent_plugin_agent_coordination::team::{LifecycleLayer, MemberLedger};
use context_management_contracts::CancellationToken;
use context_management_contracts::session::service::SessionService;
use context_management_contracts::session::{
    AppendMessageError, CloseReport, CreateSessionParams, CrossProjectResumeResult,
    DeleteMessageError, ExportResponse, ForkError, ForkOptions, ForkOutcome, InsertMessageError,
    ListSessionsParams, Message, MessageId, MessageRange, MessageRevision, MessageView,
    MessageWriteError, ReplaceMessageError, ResetMessagesError, RewindMessageError, SessionApi,
    SessionCloseReason, SessionContext, SessionDirectory, SessionError, SessionHandle, SessionInfo,
    SessionLogEntry, SessionResponse,
};
use context_management_contracts::transcript::AppendReceipt;
use core_bootstrap::runtime_facade::KernelAgentRuntimeFacade;
use core_contracts::{AgentId, SessionId};
use kernel_assembly::{KernelAssembly, binding_facts};

/// 默认父会话（调用方会话）。
pub const PARENT_SESSION: &str = "parent-session";
/// 默认调用方代理标识。
pub const CALLER_AGENT: &str = "lead";
/// 脚本 ModelPort 的固定路由（与 PR-7/PR-9 夹具一致）。
pub fn script_model() -> ModelRef {
    ModelRef::new("script", "script-model")
}

// ---------------------------------------------------------------------------
// 会话替身
// ---------------------------------------------------------------------------

/// 会话替身：记录创建参数与分叉请求，数据目录回答 `{root}/{session}`。
///
/// 其余方法按最小契约返回 NotFound/空列表：执行层与生命周期层只消费创建、分叉
/// 与数据目录三条路径。
#[derive(Clone)]
pub struct CoordSession {
    state: Arc<SessionState>,
}

struct SessionState {
    created: Mutex<Vec<CreateSessionParams>>,
    forks: Mutex<Vec<(SessionId, ForkOptions)>>,
    fork_child: Mutex<SessionId>,
    data_root: PathBuf,
}

impl CoordSession {
    /// 构造一个把会话数据目录回答成 `{data_root}/{session_id}` 的替身。
    pub fn new(data_root: PathBuf) -> Self {
        Self {
            state: Arc::new(SessionState {
                created: Mutex::new(Vec::new()),
                forks: Mutex::new(Vec::new()),
                fork_child: Mutex::new(SessionId::from("forked-child")),
                data_root,
            }),
        }
    }

    /// 按创建顺序返回全部创建参数。
    pub fn created_sessions(&self) -> Vec<CreateSessionParams> {
        self.state.created.lock().expect("created lock").clone()
    }

    /// 按调用顺序返回分叉请求（源会话＋选项）。
    pub fn fork_calls(&self) -> Vec<(SessionId, ForkOptions)> {
        self.state.forks.lock().expect("forks lock").clone()
    }

    /// 脚本化分叉出来的子会话标识。
    pub fn script_fork_child(&self, child: SessionId) {
        *self.state.fork_child.lock().expect("fork child lock") = child;
    }
}

impl SessionApi for CoordSession {
    fn create_session(
        &self,
        params: CreateSessionParams,
    ) -> BoxFuture<'_, Result<SessionHandle, SessionError>> {
        Box::pin(async move {
            let session_id = params.session_id.clone().unwrap_or_default();
            let parent_session_id = params.parent_session_id.clone();
            self.state
                .created
                .lock()
                .expect("created lock")
                .push(params);
            Ok(SessionHandle {
                context: SessionContext {
                    session_id,
                    workspace: SessionDirectory {
                        id: None,
                        cwd: None,
                    },
                    original_cwd: PathBuf::new(),
                    session_project_dir: PathBuf::new(),
                    parent_session_id,
                },
                generation: 1,
            })
        })
    }

    fn open_session<'a>(
        &'a self,
        session_id: &'a SessionId,
        _cwd: Option<PathBuf>,
        _parent_session_id: Option<&'a SessionId>,
    ) -> BoxFuture<'a, Result<SessionHandle, SessionError>> {
        Box::pin(async move {
            Ok(SessionHandle {
                context: SessionContext {
                    session_id: session_id.clone(),
                    workspace: SessionDirectory {
                        id: None,
                        cwd: None,
                    },
                    original_cwd: PathBuf::new(),
                    session_project_dir: PathBuf::new(),
                    parent_session_id: None,
                },
                generation: 1,
            })
        })
    }

    fn get_cwd(&self, _session_id: &SessionId) -> Result<PathBuf, SessionError> {
        Err(SessionError::NotFound)
    }

    fn change_cwd(
        &self,
        _session_id: &SessionId,
        _target_dir: PathBuf,
    ) -> Result<PathBuf, SessionError> {
        Err(SessionError::NotFound)
    }

    fn close_session<'a>(
        &'a self,
        _session_id: &'a SessionId,
        _reason: Option<SessionCloseReason>,
    ) -> BoxFuture<'a, Result<CloseReport, SessionError>> {
        Box::pin(async { Err(SessionError::NotFound) })
    }

    fn delete_session<'a>(
        &'a self,
        _session_id: &'a SessionId,
    ) -> BoxFuture<'a, Result<(), SessionError>> {
        Box::pin(async { Err(SessionError::NotFound) })
    }

    fn list_sessions(
        &self,
        _params: ListSessionsParams,
    ) -> BoxFuture<'_, Result<Vec<SessionResponse>, SessionError>> {
        Box::pin(async { Ok(Vec::new()) })
    }

    fn get_session<'a>(
        &'a self,
        _session_id: &'a SessionId,
    ) -> BoxFuture<'a, Result<SessionResponse, SessionError>> {
        Box::pin(async { Err(SessionError::NotFound) })
    }

    fn list_children<'a>(
        &'a self,
        _session_id: &'a SessionId,
    ) -> BoxFuture<'a, Result<Vec<SessionResponse>, ForkError>> {
        Box::pin(async { Ok(Vec::new()) })
    }

    fn agentic_session_search<'a>(
        &'a self,
        _query: &'a str,
        _logs: &'a [SessionLogEntry],
        _signal: Option<CancellationToken>,
    ) -> BoxFuture<'a, Result<Vec<SessionLogEntry>, SessionError>> {
        Box::pin(async { Ok(Vec::new()) })
    }

    fn check_cross_project_resume(
        &self,
        _session_id: &SessionId,
        _new_cwd: &std::path::Path,
    ) -> Result<CrossProjectResumeResult, SessionError> {
        Err(SessionError::NotFound)
    }

    fn export_session<'a>(
        &'a self,
        _session_id: &'a SessionId,
        _filename: Option<&'a str>,
    ) -> BoxFuture<'a, Result<ExportResponse, SessionError>> {
        Box::pin(async { Err(SessionError::NotFound) })
    }

    fn get_session_messages(
        &self,
        _session_id: &SessionId,
        _revision: Option<&MessageRevision>,
    ) -> Result<MessageView, SessionError> {
        Err(SessionError::NotFound)
    }

    fn append_message<'a>(
        &'a self,
        _session_id: &'a SessionId,
        _message: Message,
        _expected_revision: Option<MessageRevision>,
    ) -> BoxFuture<'a, Result<AppendReceipt, AppendMessageError>> {
        Box::pin(async {
            Err(AppendMessageError::Write(
                MessageWriteError::SessionNotFound,
            ))
        })
    }

    fn replace_message<'a>(
        &'a self,
        _session_id: &'a SessionId,
        _range: MessageRange,
        _messages: Vec<Message>,
        _expected_revision: Option<MessageRevision>,
    ) -> BoxFuture<'a, Result<AppendReceipt, ReplaceMessageError>> {
        Box::pin(async {
            Err(ReplaceMessageError::Write(
                MessageWriteError::SessionNotFound,
            ))
        })
    }

    fn insert_message<'a>(
        &'a self,
        _session_id: &'a SessionId,
        _before_message_id: Option<MessageId>,
        _messages: Vec<Message>,
        _expected_revision: Option<MessageRevision>,
    ) -> BoxFuture<'a, Result<AppendReceipt, InsertMessageError>> {
        Box::pin(async {
            Err(InsertMessageError::Write(
                MessageWriteError::SessionNotFound,
            ))
        })
    }

    fn delete_message<'a>(
        &'a self,
        _session_id: &'a SessionId,
        _range: MessageRange,
        _expected_revision: Option<MessageRevision>,
    ) -> BoxFuture<'a, Result<AppendReceipt, DeleteMessageError>> {
        Box::pin(async {
            Err(DeleteMessageError::Write(
                MessageWriteError::SessionNotFound,
            ))
        })
    }

    fn rewind_message<'a>(
        &'a self,
        _session_id: &'a SessionId,
        _message_id: MessageId,
        _expected_revision: Option<MessageRevision>,
    ) -> BoxFuture<'a, Result<AppendReceipt, RewindMessageError>> {
        Box::pin(async {
            Err(RewindMessageError::Write(
                MessageWriteError::SessionNotFound,
            ))
        })
    }

    fn reset_messages<'a>(
        &'a self,
        _session_id: &'a SessionId,
    ) -> BoxFuture<'a, Result<SessionInfo, ResetMessagesError>> {
        Box::pin(async { Err(ResetMessagesError(MessageWriteError::SessionNotFound)) })
    }

    fn get_session_data_dir(&self, session_id: &SessionId) -> Result<PathBuf, SessionError> {
        Ok(self.state.data_root.join(session_id.as_str()))
    }

    fn fork_session<'a>(
        &'a self,
        session_id: &'a SessionId,
        options: ForkOptions,
    ) -> BoxFuture<'a, Result<ForkOutcome, ForkError>> {
        Box::pin(async move {
            self.state
                .forks
                .lock()
                .expect("forks lock")
                .push((session_id.clone(), options.clone()));
            let child = self
                .state
                .fork_child
                .lock()
                .expect("fork child lock")
                .clone();
            Ok(ForkOutcome {
                session_id: child,
                mode: options.mode,
                path: Some(PathBuf::from("forked-child.jsonl")),
                parent_session_id: session_id.clone(),
                copied_records: 3,
            })
        })
    }
}

// ---------------------------------------------------------------------------
// 任务运行时替身
// ---------------------------------------------------------------------------

/// 任务运行时替身：记录登记、结算与终止；按构造决定宿主后台能力。
#[derive(Clone)]
pub struct CoordTasks {
    state: Arc<TaskState>,
}

struct TaskState {
    available: bool,
    next: Mutex<usize>,
    registrations: Mutex<Vec<TaskRegistration>>,
    finishes: Mutex<Vec<(TaskId, TaskTerminalResult)>>,
    stops: Mutex<Vec<(TaskId, CancelOrigin)>>,
    output_root: PathBuf,
}

impl CoordTasks {
    /// 后台能力可用：登记返回递增编号与输出位置。
    pub fn available(output_root: PathBuf) -> Self {
        Self::with_availability(true, output_root)
    }

    /// 后台能力缺席：后台派发降级同步、团队不登记任务。
    pub fn disabled() -> Self {
        Self::with_availability(false, PathBuf::new())
    }

    fn with_availability(available: bool, output_root: PathBuf) -> Self {
        Self {
            state: Arc::new(TaskState {
                available,
                next: Mutex::new(0),
                registrations: Mutex::new(Vec::new()),
                finishes: Mutex::new(Vec::new()),
                stops: Mutex::new(Vec::new()),
                output_root,
            }),
        }
    }

    /// 按登记顺序返回全部登记上下文。
    pub fn registrations(&self) -> Vec<TaskRegistration> {
        self.state
            .registrations
            .lock()
            .expect("registrations lock")
            .clone()
    }

    /// 按结算顺序返回全部终态结算。
    pub fn finishes(&self) -> Vec<(TaskId, TaskTerminalResult)> {
        self.state.finishes.lock().expect("finishes lock").clone()
    }

    /// 按请求顺序返回全部终止。
    pub fn stops(&self) -> Vec<(TaskId, CancelOrigin)> {
        self.state.stops.lock().expect("stops lock").clone()
    }
}

impl TaskRuntimePort for CoordTasks {
    fn is_available(&self) -> bool {
        self.state.available
    }

    fn register(
        &self,
        registration: TaskRegistration,
        // 主干为该接口新增了可选的取消回调；本替身只做登记，不处理取消。
        _cancel: Option<Arc<dyn Fn(CancelOrigin) + Send + Sync + 'static>>,
    ) -> Result<TaskRegistrationReceipt, TaskError> {
        if !self.state.available {
            return Err(TaskError::Unavailable);
        }
        let mut next = self.state.next.lock().expect("next lock");
        *next = next.checked_add(1).ok_or(TaskError::QuotaExhausted)?;
        let task_id = TaskId::new(format!("task-{next}"));
        self.state
            .registrations
            .lock()
            .expect("registrations lock")
            .push(registration);
        Ok(TaskRegistrationReceipt {
            handle: TaskHandle {
                task_id: task_id.clone(),
            },
            output: Some(OutputRef {
                path: self.state.output_root.join(format!("{task_id}.output")),
            }),
        })
    }

    fn progress(
        &self,
        _handle: &TaskHandle,
        _progress: TaskProgress,
    ) -> Result<TaskStatus, TaskError> {
        Ok(TaskStatus::Running)
    }

    fn finish(
        &self,
        handle: &TaskHandle,
        result: TaskTerminalResult,
    ) -> Result<TaskStatus, TaskError> {
        let status = match result.status {
            agent_coordination_contracts::ports::TaskTerminalStatus::Completed => {
                TaskStatus::Completed
            }
            agent_coordination_contracts::ports::TaskTerminalStatus::Failed => TaskStatus::Failed,
        };
        self.state
            .finishes
            .lock()
            .expect("finishes lock")
            .push((handle.task_id.clone(), result));
        Ok(status)
    }

    fn stop(&self, task_id: &TaskId, origin: CancelOrigin) -> Result<TaskStatus, TaskError> {
        self.state
            .stops
            .lock()
            .expect("stops lock")
            .push((task_id.clone(), origin));
        Ok(TaskStatus::Stopped)
    }
}

// ---------------------------------------------------------------------------
// 团队持久化替身
// ---------------------------------------------------------------------------

/// 内存团队档案：首次写入沿用调用方 revision，之后按读到的版本条件写。
///
/// 版本冲突按磁盘优先合并（与真实档案层同口径）：调用方的改动被丢弃、revision
/// 推进，生命周期层的 CAS 循环据此重试。
#[derive(Clone, Default)]
pub struct MemoryArchive {
    teams: Arc<Mutex<BTreeMap<String, TeamManifest>>>,
}

impl MemoryArchive {
    /// 构造空档案。
    pub fn new() -> Self {
        Self::default()
    }

    /// 直接放入一份档案（建队事实由用例准备）。
    pub fn insert(&self, manifest: TeamManifest) {
        self.teams
            .lock()
            .expect("archive lock")
            .insert(manifest.name.clone(), manifest);
    }

    /// 读出当前档案快照。
    pub fn get(&self, team_name: &str) -> Option<TeamManifest> {
        self.teams
            .lock()
            .expect("archive lock")
            .get(team_name)
            .cloned()
    }
}

impl TeamArchive for MemoryArchive {
    fn load<'a>(
        &'a self,
        team_name: &'a str,
    ) -> BoxFuture<'a, Result<TeamManifest, AgentCoordinationError>> {
        Box::pin(async move {
            self.teams
                .lock()
                .expect("archive lock")
                .get(team_name)
                .cloned()
                .ok_or_else(|| AgentCoordinationError::TeamNotFound {
                    team_name: team_name.to_owned(),
                })
        })
    }

    fn list<'a>(&'a self) -> BoxFuture<'a, Result<Vec<TeamManifest>, AgentCoordinationError>> {
        Box::pin(async move {
            Ok(self
                .teams
                .lock()
                .expect("archive lock")
                .values()
                .cloned()
                .collect())
        })
    }

    fn save<'a>(
        &'a self,
        manifest: TeamManifest,
        expected_revision: u64,
    ) -> BoxFuture<'a, Result<TeamManifest, AgentCoordinationError>> {
        Box::pin(async move {
            let mut teams = self.teams.lock().expect("archive lock");
            let stored = teams.get(&manifest.name).cloned();
            let mut next = match stored {
                None => manifest,
                Some(current) if current.revision == expected_revision => {
                    let mut next = manifest;
                    next.revision = current.revision.saturating_add(1);
                    next
                }
                Some(current) => {
                    // 磁盘优先：冲突时保留磁盘内容，只推进 revision。
                    let mut next = current;
                    next.revision = next.revision.saturating_add(1);
                    next
                }
            };
            next.updated_at = Utc::now();
            teams.insert(next.name.clone(), next.clone());
            Ok(next)
        })
    }

    fn delete<'a>(
        &'a self,
        team_name: &'a str,
    ) -> BoxFuture<'a, Result<(), AgentCoordinationError>> {
        Box::pin(async move {
            self.teams
                .lock()
                .expect("archive lock")
                .remove(team_name)
                .map(|_| ())
                .ok_or_else(|| AgentCoordinationError::TeamNotFound {
                    team_name: team_name.to_owned(),
                })
        })
    }
}

/// 内存消息箱：追加即分配序号，pending 返回该收件人的全部未读（不跟踪游标）。
#[derive(Clone, Default)]
pub struct MemoryMailbox {
    entries: Arc<Mutex<Vec<MailboxEntry>>>,
}

impl MemoryMailbox {
    /// 构造空消息箱。
    pub fn new() -> Self {
        Self::default()
    }

    /// 按追加顺序返回全部消息。
    pub fn entries(&self) -> Vec<MailboxEntry> {
        self.entries.lock().expect("mailbox lock").clone()
    }
}

impl Mailbox for MemoryMailbox {
    fn append<'a>(
        &'a self,
        _team_name: &'a str,
        recipient: &'a str,
        sender: &'a str,
        entry: NewMailboxEntry,
    ) -> BoxFuture<'a, Result<u64, AgentCoordinationError>> {
        Box::pin(async move {
            let mut entries = self.entries.lock().expect("mailbox lock");
            let seq = u64::try_from(entries.len())
                .unwrap_or(u64::MAX)
                .saturating_add(1);
            entries.push(MailboxEntry {
                seq,
                message_id: format!("mail-{seq}"),
                sender: sender.to_owned(),
                recipient: recipient.to_owned(),
                body: entry.body,
                structured: entry.structured,
                request_id: entry.request_id,
                expires_at: entry.expires_at,
                timestamp: Utc::now(),
            });
            Ok(seq)
        })
    }

    fn pending<'a>(
        &'a self,
        _team_name: &'a str,
        _recipient_session: &'a SessionId,
        recipient: &'a str,
        limit: usize,
    ) -> BoxFuture<'a, Result<Vec<MailboxEntry>, AgentCoordinationError>> {
        Box::pin(async move {
            Ok(self
                .entries
                .lock()
                .expect("mailbox lock")
                .iter()
                .filter(|entry| entry.recipient == recipient)
                .take(limit)
                .cloned()
                .collect())
        })
    }

    fn mark_read<'a>(
        &'a self,
        _team_name: &'a str,
        _recipient_session: &'a SessionId,
        _recipient: &'a str,
        _sender: &'a str,
        _seq: u64,
    ) -> BoxFuture<'a, Result<(), AgentCoordinationError>> {
        Box::pin(async { Ok(()) })
    }
}

/// 内存身份层：指针反查与真实身份层同口径（档案确证在册并给出代理标识）。
#[derive(Clone)]
pub struct MemoryIdentity {
    pointers: Arc<Mutex<BTreeMap<String, MembershipPointer>>>,
    archive: MemoryArchive,
}

impl MemoryIdentity {
    /// 用同一份档案构造身份层。
    pub fn new(archive: MemoryArchive) -> Self {
        Self {
            pointers: Arc::new(Mutex::new(BTreeMap::new())),
            archive,
        }
    }

    /// 读出已绑定的指针。
    pub fn pointer(&self, session_id: &SessionId) -> Option<MembershipPointer> {
        self.pointers
            .lock()
            .expect("identity lock")
            .get(session_id.as_str())
            .cloned()
    }
}

impl IdentityResolver for MemoryIdentity {
    fn resolve<'a>(
        &'a self,
        session_id: &'a SessionId,
    ) -> BoxFuture<'a, Result<Option<Identity>, AgentCoordinationError>> {
        Box::pin(async move {
            let Some(pointer) = self.pointer(session_id) else {
                return Ok(None);
            };
            let manifest = self.archive.load(&pointer.team_name).await?;
            if manifest.team_id != pointer.team_id {
                return Err(AgentCoordinationError::Internal {
                    detail: "membership points at an unknown team member".to_owned(),
                });
            }
            let member_agent_id = match pointer.role {
                TeamRole::Member => manifest
                    .members
                    .iter()
                    .find(|member| member.member_id == pointer.member_id)
                    .map(|member| member.member_agent_id.clone()),
                TeamRole::Leader => (manifest.leader_session.as_ref() == Some(session_id))
                    .then(|| manifest.leader_id.clone()),
            };
            let Some(member_agent_id) = member_agent_id else {
                return Err(AgentCoordinationError::Internal {
                    detail: "membership points at an unknown team member".to_owned(),
                });
            };
            Ok(Some(Identity {
                team_id: pointer.team_id,
                team_name: pointer.team_name,
                member_id: pointer.member_id,
                member_name: pointer.member_name,
                color: pointer.color,
                role: pointer.role,
                member_agent_id,
            }))
        })
    }

    fn bind<'a>(
        &'a self,
        session_id: &'a SessionId,
        pointer: MembershipPointer,
    ) -> BoxFuture<'a, Result<(), AgentCoordinationError>> {
        Box::pin(async move {
            self.pointers
                .lock()
                .expect("identity lock")
                .insert(session_id.as_str().to_owned(), pointer);
            Ok(())
        })
    }

    fn unbind<'a>(
        &'a self,
        session_id: &'a SessionId,
    ) -> BoxFuture<'a, Result<(), AgentCoordinationError>> {
        Box::pin(async move {
            self.pointers
                .lock()
                .expect("identity lock")
                .remove(session_id.as_str());
            Ok(())
        })
    }
}

/// 内存元数据存储：按键保存元数据，不落盘（本夹具不验证持久化布局）。
#[derive(Clone, Default)]
pub struct MemoryMetadata {
    files: Arc<Mutex<BTreeMap<String, SubagentMetadata>>>,
}

impl SubagentMetadataStore for MemoryMetadata {
    fn write_metadata<'a>(
        &'a self,
        location: &'a SubagentMetadataLocation,
        metadata: SubagentMetadata,
    ) -> BoxFuture<'a, Result<(), AgentCoordinationError>> {
        Box::pin(async move {
            let key = format!(
                "{}/{}",
                location.parent_session_id.as_str(),
                location.agent_id.as_str()
            );
            self.files
                .lock()
                .expect("metadata lock")
                .insert(key, metadata);
            Ok(())
        })
    }

    fn read_metadata<'a>(
        &'a self,
        location: &'a SubagentMetadataLocation,
    ) -> BoxFuture<'a, Result<Option<SubagentMetadata>, AgentCoordinationError>> {
        Box::pin(async move {
            let key = format!(
                "{}/{}",
                location.parent_session_id.as_str(),
                location.agent_id.as_str()
            );
            Ok(self.files.lock().expect("metadata lock").get(&key).cloned())
        })
    }
}

// ---------------------------------------------------------------------------
// 装配
// ---------------------------------------------------------------------------

/// 一次协同消费方装配：facade 运行时槽＋执行层＋团队层共用同一份上游替身。
pub struct CoordHarness {
    /// kernel 背书 facade（运行时槽的提供方）。
    pub facade: KernelAgentRuntimeFacade,
    /// 与装配同形的运行时服务：消费方经它消费 facade。
    pub runtime: Arc<AgentRuntimeService>,
    /// 会话替身。
    pub session: CoordSession,
    /// 会话服务。
    pub session_service: Arc<SessionService>,
    /// 任务运行时替身。
    pub tasks: CoordTasks,
    /// 派发门控（台账）。
    pub gate: Arc<DispatchGate>,
    /// 结果层（台账唯一写入口；无持久化台账，终态记录留在内存供断言）。
    pub results: Arc<ResultLayer>,
    /// 元数据存储替身。
    pub metadata: Arc<dyn SubagentMetadataStore>,
    /// 子代理进度上报表（主干 !483 起为执行器与台账的必需依赖）。
    pub progress: Arc<codeagent_plugin_agent_coordination::subagent::SubagentProgress>,
    /// 子代理工作区端口（主干 !489 起为执行器与台账的必需依赖）；本替身不提供隔离。
    pub workspace: Arc<dyn agent_coordination_contracts::SubagentWorkspacePort>,
    /// 后台监控台账。
    pub background_ledger: Arc<BackgroundLedger>,
    /// 代次取消令牌。
    pub signal: CancellationToken,
    /// 数据目录根（临时目录，Drop 时清理）。
    pub data_root: tempfile::TempDir,
}

impl CoordHarness {
    /// 以真实内核装配构造协同消费方装配；`interactive` 是进程级启动语义。
    pub fn new(assembly: &KernelAssembly, interactive: bool, tasks: CoordTasks) -> Self {
        let facade = KernelAgentRuntimeFacade::with_interactive(
            Arc::new(assembly.facade(binding_facts(assembly.catalog_digest.clone()))),
            interactive,
        );
        let runtime = Arc::new(AgentRuntimeService {
            api: Box::new(facade.clone()),
        });
        let data_root = tempfile::TempDir::new().expect("a temporary directory is available");
        let session = CoordSession::new(data_root.path().to_path_buf());
        let session_service = Arc::new(SessionService {
            api: Box::new(session.clone()),
        });
        let gate = Arc::new(DispatchGate::new(GateSettings::default()));
        let metadata: Arc<dyn SubagentMetadataStore> = Arc::new(MemoryMetadata::default());
        let results = Arc::new(ResultLayer::new(Arc::clone(&gate), Arc::clone(&metadata)));
        let signal = CancellationToken::new();
        // 进度上报表与台账共用同一个任务运行时端口，与生产装配的构造顺序一致。
        let progress = Arc::new(
            codeagent_plugin_agent_coordination::subagent::SubagentProgress::new(Arc::new(
                tasks.clone(),
            )),
        );
        // 本替身不提供工作区隔离：这些用例验证经内核派发，不请求隔离。
        let workspace: Arc<dyn agent_coordination_contracts::SubagentWorkspacePort> =
            Arc::new(agent_coordination_contracts::DisabledWorkspace);
        let background_ledger = Arc::new(BackgroundLedger::new(
            signal.clone(),
            Arc::new(tasks.clone()),
            Arc::clone(&progress),
            Arc::clone(&workspace),
        ));
        Self {
            facade,
            runtime,
            session,
            session_service,
            tasks,
            gate,
            results,
            metadata,
            progress,
            workspace,
            background_ledger,
            signal,
            data_root,
        }
    }

    /// 同步执行形态。
    pub fn sync(&self) -> SyncExecution {
        SyncExecution::new(
            Arc::clone(&self.runtime),
            Arc::clone(&self.session_service),
            Arc::new(self.tasks.clone()),
            Arc::clone(&self.results)
                as Arc<dyn codeagent_plugin_agent_coordination::subagent::SubagentResults>,
            Arc::clone(&self.progress),
            Arc::clone(&self.metadata),
            Arc::clone(&self.workspace),
        )
    }

    /// 后台执行形态。
    pub fn background(&self) -> BackgroundExecution {
        BackgroundExecution::new(
            Arc::clone(&self.runtime),
            Arc::clone(&self.session_service),
            Arc::new(self.tasks.clone()),
            Arc::clone(&self.results)
                as Arc<dyn codeagent_plugin_agent_coordination::subagent::SubagentResults>,
            Arc::clone(&self.background_ledger),
            Arc::clone(&self.progress),
            Arc::clone(&self.metadata),
            Arc::clone(&self.workspace),
        )
    }

    /// 可跟踪继承型 fork。
    pub fn fork_tracked(&self) -> ForkExecution {
        ForkExecution::tracked(
            Arc::clone(&self.runtime),
            Arc::clone(&self.session_service),
            Arc::new(self.tasks.clone()),
            Arc::clone(&self.results)
                as Arc<dyn codeagent_plugin_agent_coordination::subagent::SubagentResults>,
            Arc::clone(&self.background_ledger),
            Arc::clone(&self.progress),
            Arc::clone(&self.metadata),
            Arc::clone(&self.workspace),
        )
    }

    /// 静默 fork。
    pub fn fork_silent(&self) -> ForkExecution {
        ForkExecution::silent(
            Arc::clone(&self.runtime),
            Arc::clone(&self.session_service),
            Arc::clone(&self.results)
                as Arc<dyn codeagent_plugin_agent_coordination::subagent::SubagentResults>,
            Arc::clone(&self.background_ledger),
            Arc::clone(&self.workspace),
        )
    }

    /// 团队成员生命周期层＋共享轮次台账＋身份层。
    pub fn team(
        &self,
        archive: MemoryArchive,
        mailbox: MemoryMailbox,
    ) -> (LifecycleLayer, Arc<Mutex<MemberLedger>>, MemoryIdentity) {
        let identity = MemoryIdentity::new(archive.clone());
        let ledger = Arc::new(Mutex::new(MemberLedger::new(
            self.signal.clone(),
            Arc::new(self.tasks.clone()),
        )));
        let lifecycle = LifecycleLayer::new(
            Arc::clone(&self.runtime),
            Arc::clone(&self.session_service),
            Arc::new(archive),
            Arc::new(mailbox),
            Arc::new(identity.clone()),
            Arc::clone(&ledger),
            Arc::new(self.tasks.clone()),
        );
        (lifecycle, ledger, identity)
    }

    /// 按协调器的固定顺序派发：台账登记 → 按形态执行 → 台账结算（成功路径）。
    ///
    /// 与 `SubagentCoordinator::dispatch` 同序：登记先于执行，同步成功写终态、
    /// 后台/继承型受理写任务编号；静默 fork 只留内存记录。失败路径的台账结算
    /// 不在本夹具重复（由协同插件自身用例覆盖）。
    pub async fn dispatch(
        &self,
        plan: DispatchPlan,
    ) -> Result<agent_coordination_contracts::subagent::DispatchResult, AgentCoordinationError>
    {
        use agent_coordination_contracts::subagent::{DispatchResult, SubagentStatus};
        use codeagent_plugin_agent_coordination::subagent::execute_sync::SubagentExecution;
        self.results.register(plan.clone()).await?;
        let execution: Box<dyn SubagentExecution + '_> = match plan.form {
            SubagentForm::Sync => Box::new(self.sync()),
            SubagentForm::Background => Box::new(self.background()),
            SubagentForm::InheritFork => Box::new(self.fork_tracked()),
            SubagentForm::SilentFork => Box::new(self.fork_silent()),
        };
        let result = execution.execute(plan).await?;
        match &result {
            DispatchResult::Sync(sync) => {
                self.results
                    .notify_terminal(
                        &sync.agent_id,
                        SubagentStatus::Completed,
                        sync.content.as_deref(),
                    )
                    .await?;
            }
            DispatchResult::Background(background) => {
                self.results
                    .attach_task(&background.agent_id, background.task_id.clone())
                    .await?;
            }
            DispatchResult::Inherited(inherited) => {
                self.results
                    .attach_task(&inherited.agent_id, inherited.task_id.clone())
                    .await?;
            }
            DispatchResult::SilentFork(_) => {}
        }
        Ok(result)
    }

    /// 取消并 join 后台监控台账（代次退出的收束路径）。
    pub async fn drain_background(&self) {
        self.background_ledger.cancel_all();
        self.background_ledger.drain().await;
    }
}

/// 构造一份派发计划：身份、父链接与脚本模型路由固定，形态由入参决定。
pub fn plan(agent_id: &str, form: SubagentForm, task_prompt: &str) -> DispatchPlan {
    DispatchPlan {
        agent_id: AgentId::from(agent_id),
        caller: CallerContext {
            session_id: SessionId::from(PARENT_SESSION),
            agent_id: AgentId::from(CALLER_AGENT),
            agent_type: None,
        },
        parent_session_id: SessionId::from(PARENT_SESSION),
        parent_agent_id: Some(AgentId::from(CALLER_AGENT)),
        depth: 1,
        form,
        definition_name: "reviewer".to_owned(),
        system_prompt: "You are a reviewer.".to_owned(),
        presenter: AgentPresenter {
            model: Some(script_model()),
            ..AgentPresenter::default()
        },
        cwd: None,
        isolation: None,
        input: DispatchInput {
            description: "sdv coordination task".to_owned(),
            task_prompt: task_prompt.to_owned(),
            agent_type: Some("reviewer".to_owned()),
            ..DispatchInput::default()
        },
    }
}

/// 构造一份团队档案：leader 会话与代理标识刻意不同值（与真实夹具同口径）。
pub fn manifest(team_name: &str, leader_session: &str, members: Vec<Member>) -> TeamManifest {
    TeamManifest {
        team_id: format!("{team_name}-id"),
        name: team_name.to_owned(),
        description: None,
        created_at: Utc::now(),
        updated_at: Utc::now(),
        leader_id: AgentId::from("leader-agent"),
        leader_session: Some(SessionId::from(leader_session)),
        allowed_paths: Vec::new(),
        hidden_terminal_pages: Vec::new(),
        revision: 0,
        members,
    }
}

/// 构造一个已定稿的成员行（名字、标识、颜色、模型都已分配）。
pub fn member(member_id: &str, name: &str, agent_id: &str, color: Option<&str>) -> Member {
    Member {
        member_id: member_id.to_owned(),
        name: name.to_owned(),
        member_agent_id: AgentId::from(agent_id),
        agent_type: None,
        backend: agent_coordination_contracts::team::TeamBackend::InProcess,
        cwd: PathBuf::new(),
        initial_task: None,
        model: Some(agent_coordination_contracts::team::MemberModel::Specific {
            provider: "script".to_owned(),
            model: "script-model".to_owned(),
            reasoning_effort: None,
        }),
        color: color.map(str::to_owned),
        force_plan: false,
        status: MemberStatus::Idle,
        permission_mode: None,
        joined_at: Utc::now(),
        updated_at: Utc::now(),
        task_id: None,
    }
}
