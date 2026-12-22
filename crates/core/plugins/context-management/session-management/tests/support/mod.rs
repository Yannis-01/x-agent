//! 集成测试共享辅助：内存版 `SessionService` 与获取 `PluginRunContext` 的最小插件。
//!
//! `Session` 业务实现仍是桩，需要 `SessionService` 的插件测试一律挂载 `FakeSessionPlugin`。

// 每个测试二进制只用到本模块的一部分，未用项不是缺陷。
#![allow(dead_code)]

pub mod agent_runtime_events;
pub mod btw_context;
pub mod btw_model;
pub mod btw_settings;
pub mod compat_slot;
pub use compat_slot::*;
pub mod env_lock;
pub mod fake_model;
pub mod http;
pub mod loop_model;
pub mod mount;
pub mod prompt;
pub mod real_process;
mod session_helpers;
pub mod subagent_scope_ports;
pub mod trust;
pub mod window_model;
#[allow(unused_imports)]
pub use session_helpers::*;

use context_management_contracts::session::MessageExt;
use cordis_plugin_sdk::{
    Context, FiberHandle, InjectSpec, Plugin, PluginRunContext, ResourceError, Runtime, Service,
    sdk::FunctionPlugin,
};

use context_management_contracts::BoxFuture;
use context_management_contracts::context::service::ContextTokenMeterService;
use context_management_contracts::session::service::SessionService;
use context_management_contracts::session::{
    AppendMessageError, CloseReport, CreateSessionParams, CrossProjectResumeResult,
    DeleteMessageError, ExportResponse, InsertMessageError, ListSessionsParams, Message,
    MessageRevision, MessageView, MessageWriteError, ParentType, ReplaceMessageError,
    ResetMessagesError, RewindMessageError, SessionApi, SessionCloseReason, SessionContext,
    SessionDirectory, SessionError, SessionHandle, SessionInfo, SessionLogEntry, SessionResponse,
    SessionTime,
};
use context_management_contracts::transcript::AppendReceipt;
use core_contracts::CancellationToken;
pub use core_contracts::ModelRef;
pub use core_contracts::SessionId;
use std::collections::HashSet;
use std::convert::Infallible;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use tokio::runtime::Handle;

/// 测试用模型引用：只关心模型名，接入方固定为 `test`。
pub fn model_ref(model_id: &str) -> ModelRef {
    ModelRef {
        provider_id: Some("test".into()),
        model_id: model_id.to_owned(),
    }
}

#[derive(Default)]
struct State {
    sessions: HashSet<SessionId>,
    messages: Vec<Message>,
    revision: u64,
    cwd: PathBuf,
    /// 追加调用次数（含失败）：用于断言写入路径的重试行为。
    appends: usize,
    /// 为真时 `create_session` 一律失败：用于确认创建失败的错误映射。
    fail_create: bool,
    /// 为真时 `session_exists` 一律失败：用于确认存在性查询失败不被当作“存在”。
    fail_session_exists: bool,
    /// 为真时读取消息返回的修订号比写入路径认定的当前修订大 1：调用方按读到的修订提交时
    /// 必然得到修订冲突。用于驱动提交失败路径。
    stale_read_revision: bool,
    /// 会话查询回报的父子关系：`None` 是普通会话，`Parent` 是子代理会话。
    parent_type: Option<ParentType>,
}

/// 进程内单会话存储的 `SessionApi` 假实现：按 `session_id` 登记会话，消息与修订全在内存。
#[derive(Clone)]
pub struct FakeSession {
    state: Arc<Mutex<State>>,
}

impl FakeSession {
    pub fn new() -> Self {
        Self {
            state: Arc::new(Mutex::new(State {
                cwd: std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")),
                ..State::default()
            })),
        }
    }

    /// 创建一律失败的假会话存储：用于确认 `create_session` 的失败如何映射给调用方。
    pub fn with_failing_create() -> Self {
        let fake = Self::new();
        fake.locked().fail_create = true;
        fake
    }

    /// 让存在性查询一律失败的假会话存储。
    pub fn fail_session_exists(&self) {
        self.locked().fail_session_exists = true;
    }

    /// 登记会话，使读取与写入对该 `session_id` 可见。
    pub fn register(&self, session_id: &SessionId) {
        self.locked().sessions.insert(session_id.clone());
    }

    /// 把会话标记为子代理会话（带父会话）或普通会话。
    pub fn set_parent_type(&self, parent_type: Option<ParentType>) {
        self.locked().parent_type = parent_type;
    }

    /// 整体替换消息列表并递增修订。
    pub fn set_messages(&self, messages: Vec<Message>) {
        let mut state = self.locked();
        state.messages = messages;
        state.revision += 1;
    }

    pub fn messages_snapshot(&self) -> Vec<Message> {
        self.locked().messages.clone()
    }

    pub fn revision(&self) -> u64 {
        self.locked().revision
    }

    /// 让读取消息返回过期修订，使按读到的修订提交的写入得到修订冲突。
    pub fn fail_commits_with_revision_conflict(&self) {
        self.locked().stale_read_revision = true;
    }

    /// 追加消息的调用次数（含失败）：写入路径的重试行为由此观察。
    pub fn append_attempts(&self) -> usize {
        self.locked().appends
    }

    pub fn cwd(&self) -> PathBuf {
        self.locked().cwd.clone()
    }

    fn locked(&self) -> std::sync::MutexGuard<'_, State> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn handle(&self, state: &State, session_id: &SessionId) -> SessionHandle {
        SessionHandle {
            context: SessionContext {
                session_id: session_id.clone(),
                // 替身只有一个工作目录，没有工作区标识。
                workspace: SessionDirectory {
                    id: None,
                    cwd: Some(state.cwd.clone()),
                },
                original_cwd: state.cwd.clone(),
                session_cwd: state.cwd.clone(),
                session_project_dir: state.cwd.clone(),
                parent_session_id: None,
            },
            generation: 1,
        }
    }
}

fn unsupported(what: &str) -> SessionError {
    SessionError::Internal(format!("fake session does not support {what}"))
}

fn write_unsupported(what: &str) -> MessageWriteError {
    MessageWriteError::Internal(format!("fake session does not support {what}"))
}

fn revision_of(state: &State) -> MessageRevision {
    MessageRevision {
        revision_id: state.revision.to_string(),
    }
}

impl SessionApi for FakeSession {
    fn create_session(
        &self,
        params: CreateSessionParams,
    ) -> BoxFuture<'_, Result<SessionHandle, SessionError>> {
        let session_id = params
            .session_id
            .clone()
            .unwrap_or_else(|| SessionId::from("session-fake"));
        let result = {
            let mut state = self.locked();
            if state.fail_create {
                Err(SessionError::Internal("fake session cannot create".into()))
            } else if !state.sessions.insert(session_id.clone()) {
                Err(SessionError::InvalidInput(format!(
                    "session {session_id} already exists"
                )))
            } else {
                if let Some(cwd) = params.cwd {
                    state.cwd = cwd;
                }
                Ok(self.handle(&state, &session_id))
            }
        };
        Box::pin(async move { result })
    }

    fn open_session<'a>(
        &'a self,
        session_id: &'a SessionId,
        _cwd: Option<PathBuf>,
        _parent_session_id: Option<&'a SessionId>,
    ) -> BoxFuture<'a, Result<SessionHandle, SessionError>> {
        let result = {
            let state = self.locked();
            if state.sessions.contains(session_id) {
                Ok(self.handle(&state, session_id))
            } else {
                Err(SessionError::NotFound)
            }
        };
        Box::pin(async move { result })
    }

    /// 存在性：与登记表一致（未登记的会话按不存在回答）。
    fn session_exists<'a>(
        &'a self,
        session_id: &'a SessionId,
    ) -> BoxFuture<'a, Result<bool, SessionError>> {
        if self.locked().fail_session_exists {
            return Box::pin(async {
                Err(SessionError::Internal(
                    "fake session existence query failed".into(),
                ))
            });
        }
        let exists = self.locked().sessions.contains(session_id);
        Box::pin(async move { Ok(exists) })
    }

    fn get_cwd(&self, session_id: &SessionId) -> Result<PathBuf, SessionError> {
        let state = self.locked();
        if state.sessions.contains(session_id) {
            Ok(state.cwd.clone())
        } else {
            Err(SessionError::NotFound)
        }
    }

    fn change_cwd(
        &self,
        session_id: &SessionId,
        target_dir: PathBuf,
    ) -> Result<PathBuf, SessionError> {
        let mut state = self.locked();
        if !state.sessions.contains(session_id) {
            return Err(SessionError::NotFound);
        }
        let previous = state.cwd.clone();
        state.cwd = target_dir;
        Ok(previous)
    }

    /// 工作区：只由当前工作目录组成，没有工作区标识。
    fn get_workspace(&self, session_id: &SessionId) -> Result<SessionDirectory, SessionError> {
        self.get_cwd(session_id).map(|cwd| SessionDirectory {
            id: None,
            cwd: Some(cwd),
        })
    }

    /// 替身不登记工作区标识。
    fn get_workspace_id(
        &self,
        session_id: &SessionId,
    ) -> Result<Option<core_contracts::WorkspaceId>, SessionError> {
        self.get_workspace(session_id).map(|_| None)
    }

    /// 替身只有一个工作目录：创建时的工作目录与当前工作目录相同。
    fn get_create_cwd(&self, session_id: &SessionId) -> Result<PathBuf, SessionError> {
        self.get_cwd(session_id)
    }

    /// 替身的会话始终可以持久化。
    fn is_persistence_disabled(&self, session_id: &SessionId) -> Result<bool, SessionError> {
        self.get_workspace(session_id).map(|_| false)
    }

    fn delete_session<'a>(
        &'a self,
        _session_id: &'a SessionId,
    ) -> BoxFuture<'a, Result<(), SessionError>> {
        Box::pin(async { Err(SessionError::NotFound) })
    }

    fn close_session<'a>(
        &'a self,
        session_id: &'a SessionId,
        _reason: Option<SessionCloseReason>,
    ) -> BoxFuture<'a, Result<CloseReport, SessionError>> {
        let result = if self.locked().sessions.remove(session_id) {
            Ok(CloseReport {
                hooks_elapsed: None,
                mcp_disconnect_failures: Vec::new(),
                skipped_resources: Vec::new(),
                disposed: true,
            })
        } else {
            Err(SessionError::NotFound)
        };
        Box::pin(async move { result })
    }

    fn list_sessions(
        &self,
        _params: ListSessionsParams,
    ) -> BoxFuture<'_, Result<Vec<SessionResponse>, SessionError>> {
        Box::pin(async { Ok(Vec::new()) })
    }

    fn get_session<'a>(
        &'a self,
        session_id: &'a SessionId,
    ) -> BoxFuture<'a, Result<SessionResponse, SessionError>> {
        let state = self.locked();
        if !state.sessions.contains(session_id) {
            return Box::pin(async { Err(SessionError::NotFound) });
        }
        let response = SessionResponse {
            info: SessionInfo {
                id: session_id.clone(),
                directory: state.cwd.clone(),
                project_id: "test".to_string(),
                version: None,
                time: SessionTime::default(),
                parent_id: None,
                parent_type: state.parent_type,
            },
            title: None,
            tag: None,
            metadata: Default::default(),
            file_size: None,
            message_count: Some(state.messages.len() as u64),
        };
        Box::pin(async move { Ok(response) })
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
        Ok(CrossProjectResumeResult::UnknownProject)
    }

    fn export_session<'a>(
        &'a self,
        _session_id: &'a SessionId,
        _filename: Option<&'a str>,
    ) -> BoxFuture<'a, Result<ExportResponse, SessionError>> {
        Box::pin(async { Err(unsupported("export_session")) })
    }

    fn get_session_messages(
        &self,
        session_id: &SessionId,
        revision: Option<&MessageRevision>,
    ) -> Result<MessageView, SessionError> {
        let state = self.locked();
        if !state.sessions.contains(session_id) {
            return Err(SessionError::NotFound);
        }
        let current = revision_of(&state);
        if let Some(expected) = revision
            && expected.revision_id != current.revision_id
        {
            return Err(SessionError::StaleRevision {
                expected: (*expected).clone(),
                actual: current,
            });
        }
        Ok(MessageView {
            revision: if state.stale_read_revision {
                MessageRevision {
                    revision_id: (state.revision + 1).to_string(),
                }
            } else {
                current
            },
            messages: state.messages.clone(),
        })
    }

    fn append_message<'a>(
        &'a self,
        session_id: &'a SessionId,
        message: Message,
        expected_revision: Option<MessageRevision>,
    ) -> BoxFuture<'a, Result<AppendReceipt, AppendMessageError>> {
        let mut state = self.locked();
        // 先计次再判定：失败路径（会话不存在、修订过期）同样算一次写入尝试。
        state.appends += 1;
        if !state.sessions.contains(session_id) {
            return Box::pin(async {
                Err(AppendMessageError::Write(
                    MessageWriteError::SessionNotFound,
                ))
            });
        }
        if let Some(expected) = &expected_revision {
            let current = revision_of(&state);
            if expected.revision_id != current.revision_id {
                let stale = AppendMessageError::Write(MessageWriteError::StaleRevision {
                    expected: (*expected).clone(),
                    actual: current,
                });
                return Box::pin(async move { Err(stale) });
            }
        }
        state.revision += 1;
        state.messages.push(message);
        let receipt = AppendReceipt {
            entry_seq: state.messages.len() as u64,
            revision: state.revision,
            receipt_id: format!("{session_id}:{}", state.revision),
            uuid: uuid::Uuid::new_v4().to_string(),
        };
        Box::pin(async move { Ok(receipt) })
    }

    fn replace_message<'a>(
        &'a self,
        session_id: &'a SessionId,
        range: context_management_contracts::session::MessageRange,
        messages: Vec<Message>,
        expected_revision: Option<MessageRevision>,
    ) -> BoxFuture<'a, Result<AppendReceipt, ReplaceMessageError>> {
        let mut state = self.locked();
        if !state.sessions.contains(session_id) {
            return Box::pin(async {
                Err(ReplaceMessageError::Write(
                    MessageWriteError::SessionNotFound,
                ))
            });
        }
        if let Some(expected) = &expected_revision {
            let current = revision_of(&state);
            if expected.revision_id != current.revision_id {
                let stale = MessageWriteError::StaleRevision {
                    expected: expected.clone(),
                    actual: current,
                };
                return Box::pin(async move { Err(ReplaceMessageError::Write(stale)) });
            }
        }
        let Some(start) = state
            .messages
            .iter()
            .position(|message| message.head().id == range.start)
        else {
            return Box::pin(async move { Err(ReplaceMessageError::InvalidRange(range)) });
        };
        let Some(end) = state
            .messages
            .iter()
            .position(|message| message.head().id == range.end)
        else {
            return Box::pin(async move { Err(ReplaceMessageError::InvalidRange(range)) });
        };
        if start > end {
            return Box::pin(async move { Err(ReplaceMessageError::InvalidRange(range)) });
        }
        state.messages.splice(start..=end, messages);
        state.revision += 1;
        let receipt = AppendReceipt {
            entry_seq: state.messages.len() as u64,
            revision: state.revision,
            receipt_id: format!("{session_id}:{}", state.revision),
            uuid: uuid::Uuid::new_v4().to_string(),
        };
        Box::pin(async move { Ok(receipt) })
    }

    fn insert_message<'a>(
        &'a self,
        _session_id: &'a SessionId,
        _before_message_id: Option<context_management_contracts::session::MessageId>,
        _messages: Vec<Message>,
        _expected_revision: Option<MessageRevision>,
    ) -> BoxFuture<'a, Result<AppendReceipt, InsertMessageError>> {
        Box::pin(async {
            Err(InsertMessageError::Write(write_unsupported(
                "insert_message",
            )))
        })
    }

    fn delete_message<'a>(
        &'a self,
        _session_id: &'a SessionId,
        _range: context_management_contracts::session::MessageRange,
        _expected_revision: Option<MessageRevision>,
    ) -> BoxFuture<'a, Result<AppendReceipt, DeleteMessageError>> {
        Box::pin(async {
            Err(DeleteMessageError::Write(write_unsupported(
                "delete_message",
            )))
        })
    }

    fn rewind_message<'a>(
        &'a self,
        session_id: &'a SessionId,
        message_id: context_management_contracts::session::MessageId,
        expected_revision: Option<MessageRevision>,
    ) -> BoxFuture<'a, Result<AppendReceipt, RewindMessageError>> {
        let mut state = self.locked();
        if !state.sessions.contains(session_id) {
            return Box::pin(async {
                Err(RewindMessageError::Write(
                    MessageWriteError::SessionNotFound,
                ))
            });
        }
        if let Some(expected) = &expected_revision {
            let current = revision_of(&state);
            if expected.revision_id != current.revision_id {
                let stale = MessageWriteError::StaleRevision {
                    expected: (*expected).clone(),
                    actual: current,
                };
                return Box::pin(async move { Err(RewindMessageError::Write(stale)) });
            }
        }
        let Some(index) = state
            .messages
            .iter()
            .position(|message| message.head().id == message_id)
        else {
            return Box::pin(async move { Err(RewindMessageError::AnchorNotFound(message_id)) });
        };
        state.revision += 1;
        state.messages.truncate(index);
        let receipt = AppendReceipt {
            entry_seq: state.messages.len() as u64,
            revision: state.revision,
            receipt_id: format!("{session_id}:{}", state.revision),
            uuid: uuid::Uuid::new_v4().to_string(),
        };
        Box::pin(async move { Ok(receipt) })
    }

    fn reset_messages<'a>(
        &'a self,
        _session_id: &'a SessionId,
    ) -> BoxFuture<'a, Result<SessionInfo, ResetMessagesError>> {
        Box::pin(async { Err(ResetMessagesError(write_unsupported("reset_messages"))) })
    }
}

/// 把 `FakeSession` 发布为当前代次的 `SessionService`。
pub struct FakeSessionPlugin;

impl Plugin for FakeSessionPlugin {
    type Config = Arc<FakeSession>;
    type Input = Arc<FakeSession>;
    type PrepareError = Infallible;
    type ApplyError = ResourceError;

    fn name(&self) -> &str {
        SessionService::NAME
    }

    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(config)
    }

    fn inject(&self, _input: &Self::Input) -> InjectSpec {
        InjectSpec::none()
    }

    async fn apply(
        &self,
        context: PluginRunContext,
        session: &Self::Input,
    ) -> Result<(), ResourceError> {
        context.provide(Arc::new(SessionService {
            api: Box::new((**session).clone()),
        }))?;
        Ok(())
    }
}

/// 创建独立运行时并返回根上下文。
pub fn runtime() -> (Runtime, Context) {
    let runtime = Runtime::new(Handle::current());
    let context = runtime.context();
    (runtime, context)
}

/// 挂载一个空插件，返回它拿到的 `PluginRunContext`（用于直接构造需要发布事件的业务实例）。
pub async fn plugin_run_context(context: &Context) -> (PluginRunContext, FiberHandle) {
    let (send, receive) = tokio::sync::oneshot::channel();
    let send = Mutex::new(Some(send));
    let fiber = context
        .plugin(
            FunctionPlugin::new(
                "test.run-context",
                move |run: PluginRunContext, _: Arc<()>| {
                    let _ = send.lock().unwrap().take().unwrap().send(run);
                    async { Ok::<_, Infallible>(()) }
                },
            )
            .inject(InjectSpec::none().optional::<ContextTokenMeterService>()),
            (),
        )
        .await
        .unwrap();
    let run = receive.await.unwrap();
    (run, fiber)
}
