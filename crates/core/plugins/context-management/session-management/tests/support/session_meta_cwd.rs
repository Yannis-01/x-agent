//! `session-meta-cwd` 测试用的可注入替身：会话、转录、会话元数据、事件出口与三个服务发布插件。
//!
//! 会话替身只实现工作目录语义（`get_cwd` / `change_cwd` / `get_workspace*` / `get_create_cwd` /
//! `get_session`），并能模拟"只存在于存储里、尚未登记"的会话（`open_session` 时才登记）；其余方法
//! 一律返回 `SessionError::Internal`：`session-meta-cwd` 的业务路径不会调到它们，调到即是缺陷。
//!
//! 转录替身记录 `flush` 与 `relocate_transcript` 的调用序，并支持注入失败与"挂住迁移"的闸门——
//! 后者用来断言同一会话的 `cd` 串行执行（并发两项时迁移的最大并行度必须是 1）。
//!
//! 会话元数据替身记录每一次写入，并可切换为"写入失败"，用来断言工作目录写入 session-meta 的
//! 时机，以及写入失败时 `cd` 的回滚。

// 本文件被业务单测与插件接线测试分别以 `#[path]` 引入，未用到的辅助项不是缺陷。
#![allow(dead_code)]

use std::collections::HashMap;
use std::future::ready;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use context_management_contracts::BoxFuture;
use context_management_contracts::session::service::SessionService;
use context_management_contracts::session::service::session_meta::SessionMetaService;
use context_management_contracts::session::session_meta::{
    DeleteSessionMetaParams, META_PROJECTION_VERSION, MetaChangedEntry, MetaError, MetaReceipt,
    MetaSnapshot, MetaValue, SessionMetaApi, SessionMetaLifecycle, SetSessionMetaParams,
};
use context_management_contracts::session::session_meta_cwd::SessionCwdChangePayload;
use context_management_contracts::session::{
    AppendMessageError, CloseReport, CreateSessionParams, CrossProjectResumeResult,
    DeleteMessageError, ExportResponse, InsertMessageError, ListSessionsParams, Message,
    MessageRevision, MessageView, MessageWriteError, ReplaceMessageError, ResetMessagesError,
    RewindMessageError, SessionApi, SessionCloseReason, SessionContext, SessionDirectory,
    SessionError, SessionHandle, SessionInfo, SessionLogEntry, SessionResponse, SessionTime,
};
use context_management_contracts::transcript::empty_entry_stream;
use context_management_contracts::transcript::service::TranscriptService;
use context_management_contracts::transcript::transcript::MetadataEventSource;
use context_management_contracts::transcript::transcript::{
    AppendReceipt, BoxEntryStream, DeleteReport, EntryInput, EntryRecord, OperationId, ReadChunk,
    ReadParams, ReadStreamParams, Revision, StoreError, TranscriptApi, TranscriptError,
    TranscriptSummary, TranscriptTarget,
};
use cordis_plugin_sdk::{InjectSpec, Plugin, PluginRunContext, ResourceError, Service};
use core_contracts::{SessionId, WorkspaceId};
use tokio::sync::Notify;

use codeagent_plugin_session_management::codeagent::session_meta_cwd::{
    CwdEventSink, CwdScopeSwitch, SessionMetaCwd, SystemClock,
};
use codeagent_plugin_session_management::codeagent::transcript::PendingInits;
use codeagent_plugin_session_management::codeagent::workspace_trust::DirectoryTrust;

/// 替身不支持的方法统一报内部错误：`session-meta-cwd` 调到它们是缺陷，不能静默成功。
fn unsupported(what: &str) -> SessionError {
    SessionError::Internal(format!("fake session does not support {what}"))
}

/// 替身能给出的会话句柄：工作区由 `cwd` 构造，代次固定为 1。
fn fake_handle(session_id: &SessionId, cwd: PathBuf) -> SessionHandle {
    SessionHandle {
        context: SessionContext {
            session_id: session_id.clone(),
            workspace: SessionDirectory {
                id: None,
                cwd: Some(cwd.clone()),
            },
            original_cwd: cwd.clone(),
            session_cwd: cwd.clone(),
            session_project_dir: cwd,
            parent_session_id: None,
        },
        generation: 1,
    }
}

// ---- 会话替身 ----

/// 一个替身会话的工作目录状态。
#[derive(Clone, Debug, Default)]
struct FakeWorkspace {
    /// 当前工作目录（`workspace.cwd`）：`change_cwd` 与 `change_current_cwd` 都改它。
    cwd: PathBuf,
    /// 真实工作目录（`session_cwd`）：只有 `change_cwd` 改它，`change_current_cwd` 不改。
    session_cwd: PathBuf,
    /// 创建会话时的工作目录：登记后不再改变。
    created_cwd: PathBuf,
    /// 是否禁用持久化：`is_persistence_disabled` 读这里，覆盖"会话没有转录"分支。
    persistence_disabled: bool,
}

impl FakeWorkspace {
    /// 登记一个会话：创建时的工作目录与当前工作目录相同。
    fn registered(cwd: PathBuf) -> Self {
        Self {
            created_cwd: cwd.clone(),
            session_cwd: cwd.clone(),
            cwd,
            persistence_disabled: false,
        }
    }
}

#[derive(Default)]
struct SessionState {
    sessions: HashMap<SessionId, FakeWorkspace>,
    /// 只存在于存储里、尚未登记的会话及其记录的工作目录：`open_session` 据此登记。
    stored: HashMap<SessionId, PathBuf>,
    /// 被 `open_session` 恢复过的会话，按恢复顺序。
    opens: Vec<SessionId>,
    /// 为真时 `get_session` 返回 `Internal`：用来覆盖"富化失败降级"。
    fail_get_session: bool,
}

/// 进程内的 `SessionApi` 替身：登记会话即赋予工作目录。
#[derive(Clone, Default)]
pub struct CwdFakeSession {
    state: Arc<Mutex<SessionState>>,
}

impl CwdFakeSession {
    pub fn new() -> Self {
        Self::default()
    }

    fn locked(&self) -> std::sync::MutexGuard<'_, SessionState> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// 登记一个会话及其工作目录。
    pub fn register(&self, session_id: &SessionId, cwd: impl Into<PathBuf>) {
        self.locked()
            .sessions
            .insert(session_id.clone(), FakeWorkspace::registered(cwd.into()));
    }

    /// 当前工作目录；会话未登记时为 `None`。
    pub fn cwd_of(&self, session_id: &SessionId) -> Option<PathBuf> {
        self.locked()
            .sessions
            .get(session_id)
            .map(|workspace| workspace.cwd.clone())
    }

    /// 让一个会话"只存在于存储里"：尚未登记，`open_session` 时才按 `cwd` 登记。
    pub fn store_dormant(&self, session_id: &SessionId, cwd: impl Into<PathBuf>) {
        self.locked().stored.insert(session_id.clone(), cwd.into());
    }

    /// 被 `open_session` 恢复过的会话，按恢复顺序。
    pub fn opened(&self) -> Vec<SessionId> {
        self.locked().opens.clone()
    }

    /// 让之后的 `get_session` 一律返回 `Internal`。
    pub fn fail_get_session(&self, on: bool) {
        self.locked().fail_get_session = on;
    }

    /// 把会话标成"禁用持久化"：`cd` 据此跳转录 flush 与迁移。
    pub fn disable_persistence(&self, session_id: &SessionId) {
        let mut state = self.locked();
        if let Some(workspace) = state.sessions.get_mut(session_id) {
            workspace.persistence_disabled = true;
        }
    }
}

impl SessionApi for CwdFakeSession {
    fn create_session(
        &self,
        _params: CreateSessionParams,
    ) -> BoxFuture<'_, Result<SessionHandle, SessionError>> {
        Box::pin(async { Err(unsupported("create_session")) })
    }

    fn open_session<'a>(
        &'a self,
        session_id: &'a SessionId,
        cwd: Option<PathBuf>,
        _parent_session_id: Option<&'a SessionId>,
    ) -> BoxFuture<'a, Result<SessionHandle, SessionError>> {
        Box::pin(async move {
            let mut state = self.locked();
            if let Some(workspace) = state.sessions.get(session_id) {
                let cwd = workspace.cwd.clone();
                drop(state);
                return Ok(fake_handle(session_id, cwd));
            }
            let Some(recorded) = state.stored.get(session_id).cloned() else {
                return Err(SessionError::NotFound);
            };
            let cwd = cwd.unwrap_or(recorded);
            state
                .sessions
                .insert(session_id.clone(), FakeWorkspace::registered(cwd.clone()));
            state.opens.push(session_id.clone());
            drop(state);
            Ok(fake_handle(session_id, cwd))
        })
    }

    fn get_cwd(&self, session_id: &SessionId) -> Result<PathBuf, SessionError> {
        self.locked()
            .sessions
            .get(session_id)
            .map(|workspace| workspace.cwd.clone())
            .ok_or(SessionError::NotFound)
    }

    fn get_session_cwd(&self, session_id: &SessionId) -> Result<PathBuf, SessionError> {
        self.locked()
            .sessions
            .get(session_id)
            .map(|workspace| workspace.session_cwd.clone())
            .ok_or(SessionError::NotFound)
    }

    fn change_cwd(
        &self,
        session_id: &SessionId,
        target_dir: PathBuf,
    ) -> Result<PathBuf, SessionError> {
        let mut state = self.locked();
        let workspace = state
            .sessions
            .get_mut(session_id)
            .ok_or(SessionError::NotFound)?;
        let previous = std::mem::replace(&mut workspace.cwd, target_dir.clone());
        workspace.session_cwd = target_dir;
        Ok(previous)
    }

    fn change_current_cwd(
        &self,
        session_id: &SessionId,
        target_dir: PathBuf,
    ) -> Result<PathBuf, SessionError> {
        let mut state = self.locked();
        let workspace = state
            .sessions
            .get_mut(session_id)
            .ok_or(SessionError::NotFound)?;
        Ok(std::mem::replace(&mut workspace.cwd, target_dir))
    }

    fn get_workspace(&self, session_id: &SessionId) -> Result<SessionDirectory, SessionError> {
        self.get_cwd(session_id).map(|cwd| SessionDirectory {
            id: None,
            cwd: Some(cwd),
        })
    }

    fn get_workspace_id(
        &self,
        session_id: &SessionId,
    ) -> Result<Option<WorkspaceId>, SessionError> {
        self.locked()
            .sessions
            .get(session_id)
            .map(|_| None)
            .ok_or(SessionError::NotFound)
    }

    /// 创建会话时的工作目录：登记后不随 `change_cwd` 改变。
    fn get_create_cwd(&self, session_id: &SessionId) -> Result<PathBuf, SessionError> {
        self.locked()
            .sessions
            .get(session_id)
            .map(|workspace| workspace.created_cwd.clone())
            .ok_or(SessionError::NotFound)
    }

    fn is_persistence_disabled(&self, session_id: &SessionId) -> Result<bool, SessionError> {
        self.locked()
            .sessions
            .get(session_id)
            .map(|workspace| workspace.persistence_disabled)
            .ok_or(SessionError::NotFound)
    }

    fn close_session<'a>(
        &'a self,
        _session_id: &'a SessionId,
        _reason: Option<SessionCloseReason>,
    ) -> BoxFuture<'a, Result<CloseReport, SessionError>> {
        Box::pin(async { Err(unsupported("close_session")) })
    }

    fn delete_session<'a>(
        &'a self,
        _session_id: &'a SessionId,
    ) -> BoxFuture<'a, Result<(), SessionError>> {
        Box::pin(async { Err(unsupported("delete_session")) })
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
        if state.fail_get_session {
            return Box::pin(async { Err(unsupported("get_session")) });
        }
        let Some(workspace) = state.sessions.get(session_id) else {
            return Box::pin(async { Err(SessionError::NotFound) });
        };
        let response = SessionResponse {
            info: SessionInfo {
                id: session_id.clone(),
                directory: workspace.cwd.clone(),
                project_id: "fake-project".to_string(),
                version: None,
                time: SessionTime::default(),
                parent_id: None,
                parent_type: None,
            },
            title: Some("fake session".to_string()),
            tag: None,
            metadata: Default::default(),
            file_size: None,
            message_count: Some(0),
        };
        Box::pin(async move { Ok(response) })
    }

    fn agentic_session_search<'a>(
        &'a self,
        _query: &'a str,
        _logs: &'a [SessionLogEntry],
        _signal: Option<core_contracts::CancellationToken>,
    ) -> BoxFuture<'a, Result<Vec<SessionLogEntry>, SessionError>> {
        Box::pin(async { Ok(Vec::new()) })
    }

    fn check_cross_project_resume(
        &self,
        _session_id: &SessionId,
        _new_cwd: &Path,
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
        _revision: Option<&MessageRevision>,
    ) -> Result<MessageView, SessionError> {
        if self.locked().sessions.contains_key(session_id) {
            Ok(MessageView {
                revision: MessageRevision {
                    revision_id: "0".to_string(),
                },
                messages: Vec::new(),
            })
        } else {
            Err(SessionError::NotFound)
        }
    }

    fn append_message<'a>(
        &'a self,
        _session_id: &'a SessionId,
        _message: Message,
        _expected_revision: Option<MessageRevision>,
    ) -> BoxFuture<'a, Result<AppendReceipt, AppendMessageError>> {
        Box::pin(async {
            Err(AppendMessageError::Write(MessageWriteError::Internal(
                "fake session does not support append_message".to_string(),
            )))
        })
    }

    fn replace_message<'a>(
        &'a self,
        _session_id: &'a SessionId,
        _range: context_management_contracts::session::MessageRange,
        _messages: Vec<Message>,
        _expected_revision: Option<MessageRevision>,
    ) -> BoxFuture<'a, Result<AppendReceipt, ReplaceMessageError>> {
        Box::pin(async {
            Err(ReplaceMessageError::Write(MessageWriteError::Internal(
                "fake session does not support replace_message".to_string(),
            )))
        })
    }

    fn insert_message<'a>(
        &'a self,
        _session_id: &'a SessionId,
        _before_message_id: Option<context_management_contracts::session::MessageId>,
        _messages: Vec<Message>,
        _expected_revision: Option<MessageRevision>,
    ) -> BoxFuture<'a, Result<AppendReceipt, InsertMessageError>> {
        Box::pin(async {
            Err(InsertMessageError::Write(MessageWriteError::Internal(
                "fake session does not support insert_message".to_string(),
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
            Err(DeleteMessageError::Write(MessageWriteError::Internal(
                "fake session does not support delete_message".to_string(),
            )))
        })
    }

    fn rewind_message<'a>(
        &'a self,
        _session_id: &'a SessionId,
        _message_id: context_management_contracts::session::MessageId,
        _expected_revision: Option<MessageRevision>,
    ) -> BoxFuture<'a, Result<AppendReceipt, RewindMessageError>> {
        Box::pin(async {
            Err(RewindMessageError::Write(MessageWriteError::Internal(
                "fake session does not support rewind_message".to_string(),
            )))
        })
    }

    fn reset_messages<'a>(
        &'a self,
        _session_id: &'a SessionId,
    ) -> BoxFuture<'a, Result<SessionInfo, ResetMessagesError>> {
        Box::pin(async {
            Err(ResetMessagesError(MessageWriteError::Internal(
                "fake session does not support reset_messages".to_string(),
            )))
        })
    }
}

// ---- 转录替身 ----

#[derive(Default)]
struct TranscriptState {
    /// 每次成功 `flush` 的会话，按调用顺序。
    flushed: Vec<SessionId>,
    /// 每次 `flush` 调用的会话（含失败）。
    flush_calls: Vec<SessionId>,
    /// 每次 `relocate_transcript` 的会话与目标工作目录。
    relocations: Vec<(SessionId, PathBuf)>,
    /// `flush` 注入的失败。
    flush_error: Option<TranscriptError>,
    /// `relocate_transcript` 注入的失败。
    relocate_error: Option<TranscriptError>,
    /// 设定后下一次迁移在返回前等待被放行：用来让两次并发 `cd` 的迁移重叠。
    gate: Option<Arc<Notify>>,
    /// 当前正在执行的迁移数（`cd` 串行时应恒 ≤ 1）。
    in_flight: usize,
    /// 观察到的迁移最大并行度。
    max_in_flight: usize,
}

/// `TranscriptApi` 替身：只记录 `flush` / `relocate_transcript`，其余方法报后端不可用。
#[derive(Clone, Default)]
pub struct CwdFakeTranscript {
    state: Arc<Mutex<TranscriptState>>,
}

impl CwdFakeTranscript {
    pub fn new() -> Self {
        Self::default()
    }

    fn locked(&self) -> std::sync::MutexGuard<'_, TranscriptState> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// 成功 `flush` 的会话，按调用顺序。
    pub fn flushed(&self) -> Vec<SessionId> {
        self.locked().flushed.clone()
    }

    /// 全部 `flush` 调用（含失败）。
    pub fn flush_calls(&self) -> Vec<SessionId> {
        self.locked().flush_calls.clone()
    }

    /// 全部 `relocate_transcript` 调用。
    pub fn relocations(&self) -> Vec<(SessionId, PathBuf)> {
        self.locked().relocations.clone()
    }

    /// 观察到的迁移最大并行度。
    pub fn max_in_flight(&self) -> usize {
        self.locked().max_in_flight
    }

    /// 让之后的 `flush` 返回给定的错误。
    pub fn fail_flush(&self, error: TranscriptError) {
        self.locked().flush_error = Some(error);
    }

    /// 让之后的 `relocate_transcript` 返回给定的错误。
    pub fn fail_relocate(&self, error: TranscriptError) {
        self.locked().relocate_error = Some(error);
    }

    /// 清掉 `flush` / `relocate_transcript` 注入的失败。
    pub fn clear_failures(&self) {
        let mut state = self.locked();
        state.flush_error = None;
        state.relocate_error = None;
    }

    /// 让下一次迁移在返回前等待 `release.notify_one()`；只对下一次生效。
    pub fn hold_relocate(&self, release: Arc<Notify>) {
        self.locked().gate = Some(release);
    }
}

impl TranscriptApi for CwdFakeTranscript {
    fn register_store(
        &self,
        _backend: Box<
            dyn context_management_contracts::transcript::transcript::TranscriptStoreBackend,
        >,
    ) -> Result<(), StoreError> {
        Ok(())
    }

    fn unregister_store(&self, _backend_kind: &str) -> Result<(), StoreError> {
        Ok(())
    }

    fn create_transcripts<'a>(
        &'a self,
        _session_id: &'a SessionId,
        _working_directory: &'a Path,
        _parent_session_id: Option<SessionId>,
    ) -> BoxFuture<'a, Result<(), TranscriptError>> {
        Box::pin(async { Ok(()) })
    }

    fn append_entry<'a>(
        &'a self,
        session_id: &'a SessionId,
        _entry: EntryInput,
        _expected_revision: Option<Revision>,
        _operation_id: Option<OperationId>,
    ) -> BoxFuture<'a, Result<AppendReceipt, TranscriptError>> {
        Box::pin(async move { Err(unavailable(session_id)) })
    }

    fn read_events<'a>(
        &'a self,
        _target: &'a TranscriptTarget,
        _params: &'a ReadParams,
    ) -> BoxFuture<'a, Result<Vec<EntryRecord>, TranscriptError>> {
        Box::pin(async { Ok(Vec::new()) })
    }

    fn read_events_stream<'a>(
        &'a self,
        _target: &'a TranscriptTarget,
        _params: ReadStreamParams,
        _chunk: ReadChunk,
    ) -> BoxEntryStream<'a> {
        empty_entry_stream()
    }

    fn flush<'a>(
        &'a self,
        session_id: &'a SessionId,
    ) -> BoxFuture<'a, Result<(), TranscriptError>> {
        let result = {
            let mut state = self.locked();
            state.flush_calls.push(session_id.clone());
            match &state.flush_error {
                Some(error) => Err(error.clone()),
                None => {
                    state.flushed.push(session_id.clone());
                    Ok(())
                }
            }
        };
        Box::pin(async move { result })
    }

    fn relocate_transcript<'a>(
        &'a self,
        session_id: &'a SessionId,
        to_working_directory: &'a Path,
    ) -> BoxFuture<'a, Result<(), TranscriptError>> {
        let (result, gate) = {
            let mut state = self.locked();
            state
                .relocations
                .push((session_id.clone(), to_working_directory.to_path_buf()));
            state.in_flight += 1;
            state.max_in_flight = state.max_in_flight.max(state.in_flight);
            let result = match &state.relocate_error {
                Some(error) => Err(error.clone()),
                None => Ok(()),
            };
            (result, state.gate.take())
        };
        Box::pin(async move {
            if let Some(release) = gate {
                release.notified().await;
            }
            let mut state = self.locked();
            state.in_flight = state.in_flight.saturating_sub(1);
            result
        })
    }

    fn delete_transcript<'a>(
        &'a self,
        session_id: &'a SessionId,
        await_deletion: bool,
    ) -> BoxFuture<'a, Result<DeleteReport, TranscriptError>> {
        let report = DeleteReport {
            session_id: session_id.as_str().to_owned(),
            unflushed_count: 0,
            file_removed: await_deletion.then_some(false),
            awaited: await_deletion,
        };
        Box::pin(async move { Ok(report) })
    }

    fn list_transcripts(
        &self,
        _limit: Option<u32>,
    ) -> BoxFuture<'_, Result<Vec<TranscriptSummary>, TranscriptError>> {
        Box::pin(async { Ok(Vec::new()) })
    }
}

fn unavailable(session_id: &SessionId) -> TranscriptError {
    TranscriptError::BackendUnavailable {
        session_id: session_id.as_str().to_owned(),
    }
}

// ---- 事件出口 ----

/// 记录型事件出口：把目录变更事件收进内存供断言。
#[derive(Clone, Default)]
pub struct RecordingEvents {
    payloads: Arc<Mutex<Vec<SessionCwdChangePayload>>>,
    /// 每条事件外层的会话标识，与 `payloads` 一一对应。
    sessions: Arc<Mutex<Vec<SessionId>>>,
}

impl RecordingEvents {
    pub fn new() -> Self {
        Self::default()
    }

    /// 已收到的事件载荷，按发布顺序。
    pub fn payloads(&self) -> Vec<SessionCwdChangePayload> {
        self.payloads
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    /// 已收到事件的外层会话标识，按发布顺序。
    pub fn sessions(&self) -> Vec<SessionId> {
        self.sessions
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }
}

impl CwdEventSink for RecordingEvents {
    fn directory_changed(&self, session_id: &SessionId, payload: SessionCwdChangePayload) {
        self.sessions
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push(session_id.clone());
        self.payloads
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push(payload);
    }
}

/// 记录 `cd` 之后的会话作用域改绑：会话标识与新目录。
#[derive(Clone, Default)]
pub struct RecordingScope {
    switches: Arc<Mutex<Vec<(SessionId, PathBuf)>>>,
    failure: Arc<Mutex<Option<String>>>,
}

impl RecordingScope {
    pub fn new() -> Self {
        Self::default()
    }

    /// 已收到的作用域改绑，按调用顺序。
    pub fn switches(&self) -> Vec<(SessionId, PathBuf)> {
        self.switches
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    /// 让之后的改绑失败并返回 `reason`。
    pub fn fail_switch(&self, reason: &str) {
        *self
            .failure
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(reason.to_owned());
    }

    /// 撤掉失败注入。
    pub fn clear_failure(&self) {
        *self
            .failure
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
    }
}

impl CwdScopeSwitch for RecordingScope {
    fn switch_workspace(&self, session_id: &SessionId, directory: &Path) -> Result<(), String> {
        self.switches
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push((session_id.clone(), directory.to_path_buf()));
        match self
            .failure
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
        {
            Some(reason) => Err(reason),
            None => Ok(()),
        }
    }
}

// ---- 装配辅助 ----

/// 装配一个使用替身的业务实例（事件出口由调用方持有以便断言）。
pub fn business(
    session: &Arc<CwdFakeSession>,
    transcript: &CwdFakeTranscript,
    meta: &CwdFakeMeta,
    events: &RecordingEvents,
) -> Arc<SessionMetaCwd> {
    business_with_trust(session, transcript, meta, events, None)
}

/// 装配一个带信任判定的业务实例；`trust` 为 `None` 时按未受信任处理。
pub fn business_with_trust(
    session: &Arc<CwdFakeSession>,
    transcript: &CwdFakeTranscript,
    meta: &CwdFakeMeta,
    events: &RecordingEvents,
    trust: Option<Arc<dyn DirectoryTrust>>,
) -> Arc<SessionMetaCwd> {
    business_with_pending(
        session,
        transcript,
        meta,
        events,
        trust,
        PendingInits::default(),
    )
}

/// 同 [`business_with_trust`]，但由调用方提供待落盘登记表（延迟落盘的用例使用）。
pub fn business_with_pending(
    session: &Arc<CwdFakeSession>,
    transcript: &CwdFakeTranscript,
    meta: &CwdFakeMeta,
    events: &RecordingEvents,
    trust: Option<Arc<dyn DirectoryTrust>>,
    pending: PendingInits,
) -> Arc<SessionMetaCwd> {
    business_with_scope(session, transcript, meta, events, trust, pending, None)
}

/// 同 [`business_with_pending`]，并可注入 `cd` 之后的作用域改绑端口。
pub fn business_with_scope(
    session: &Arc<CwdFakeSession>,
    transcript: &CwdFakeTranscript,
    meta: &CwdFakeMeta,
    events: &RecordingEvents,
    trust: Option<Arc<dyn DirectoryTrust>>,
    pending: PendingInits,
    scope: Option<Arc<dyn CwdScopeSwitch>>,
) -> Arc<SessionMetaCwd> {
    Arc::new(
        SessionMetaCwd::new(
            Arc::new(SessionService {
                api: Box::new((**session).clone()),
            }),
            Arc::new(TranscriptService {
                api: Box::new(transcript.clone()),
            }),
            Arc::new(SessionMetaService {
                lifecycle: Box::new(CwdFakeLifecycle::default()),
                api: Box::new(meta.clone()),
            }),
            pending,
            Arc::new(events.clone()),
            Arc::new(SystemClock),
        )
        .with_directory_trust(trust)
        .with_scope_switch(scope),
    )
}

/// 把会话替身发布为 `SessionService`（插件接线测试用）。
pub struct FakeSessionServicePlugin;

impl Plugin for FakeSessionServicePlugin {
    type Config = Arc<CwdFakeSession>;
    type Input = Arc<CwdFakeSession>;
    type PrepareError = std::convert::Infallible;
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
        ctx: PluginRunContext,
        session: &Self::Input,
    ) -> Result<(), ResourceError> {
        ctx.provide(Arc::new(SessionService {
            api: Box::new((**session).clone()),
        }))?;
        Ok(())
    }
}

/// 把转录替身发布为 `TranscriptService`（插件接线测试用）。
pub struct FakeTranscriptServicePlugin;

impl Plugin for FakeTranscriptServicePlugin {
    type Config = Arc<CwdFakeTranscript>;
    type Input = Arc<CwdFakeTranscript>;
    type PrepareError = std::convert::Infallible;
    type ApplyError = ResourceError;

    fn name(&self) -> &str {
        TranscriptService::NAME
    }

    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(config)
    }

    fn inject(&self, _input: &Self::Input) -> InjectSpec {
        InjectSpec::none()
    }

    async fn apply(
        &self,
        ctx: PluginRunContext,
        transcript: &Self::Input,
    ) -> Result<(), ResourceError> {
        ctx.provide(Arc::new(TranscriptService {
            api: Box::new((**transcript).clone()),
        }))?;
        Ok(())
    }
}

// ---- 会话元数据替身 ----

/// 把**空的**待落盘登记表发布为服务（插件接线测试用）：所有会话都按「已落盘」处理，
/// 记账写入因此照常落盘——与延迟落盘之前的行为一致。
pub struct FakePendingInitsPlugin;

impl Plugin for FakePendingInitsPlugin {
    type Config = ();
    type Input = ();
    type PrepareError = std::convert::Infallible;
    type ApplyError = ResourceError;

    fn name(&self) -> &str {
        PendingInits::NAME
    }

    fn prepare(&self, (): Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(())
    }

    fn inject(&self, _input: &Self::Input) -> InjectSpec {
        InjectSpec::none()
    }

    async fn apply(&self, ctx: PluginRunContext, (): &Self::Input) -> Result<(), ResourceError> {
        ctx.provide(Arc::new(PendingInits::default()))?;
        Ok(())
    }
}

/// 一条已写入的元数据记录：`(plugin_name, name, value)`。
pub type CwdMetaWrite = (String, String, MetaValue);

/// 会话元数据替身：按 `(plugin_name, name)` 保存当前值，并按顺序记录每一次写入。
///
/// `fail_writes` 打开后写入一律返回 `Persist`，用来模拟事件提交失败。
#[derive(Clone, Default)]
pub struct CwdFakeMeta {
    values: Arc<Mutex<HashMap<(String, String), MetaValue>>>,
    writes: Arc<Mutex<Vec<CwdMetaWrite>>>,
    fail_writes: Arc<AtomicBool>,
}

impl CwdFakeMeta {
    pub fn new() -> Self {
        Self::default()
    }

    /// 让之后的写入全部失败。
    pub fn fail_writes(&self) {
        self.fail_writes.store(true, Ordering::SeqCst);
    }

    /// 已写入的记录，按写入顺序。
    pub fn writes(&self) -> Vec<CwdMetaWrite> {
        self.writes
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    /// 一个字段的当前值。
    pub fn value(&self, plugin_name: &str, name: &str) -> Option<MetaValue> {
        self.values
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(&(plugin_name.to_owned(), name.to_owned()))
            .cloned()
    }

    fn values(&self) -> std::sync::MutexGuard<'_, HashMap<(String, String), MetaValue>> {
        self.values
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn record(&self, write: CwdMetaWrite) -> u64 {
        let mut writes = self
            .writes
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        writes.push(write);
        writes.len() as u64
    }
}

/// 替身回执：修订号取写入序号，只用于断言调用链。
fn fake_receipt(
    session_id: &SessionId,
    plugin_name: &str,
    name: &str,
    value: Option<MetaValue>,
    source: MetadataEventSource,
    revision: u64,
) -> MetaReceipt {
    MetaReceipt {
        session_id: session_id.clone(),
        transcript_revision: revision,
        metadata_projection_revision: revision,
        projection_version: META_PROJECTION_VERSION,
        changed_entries: vec![MetaChangedEntry {
            plugin_name: plugin_name.to_owned(),
            name: name.to_owned(),
            value,
            source,
            transcript_revision: revision,
            metadata_projection_revision: revision,
        }],
        effective_snapshot: Default::default(),
    }
}

impl SessionMetaApi for CwdFakeMeta {
    fn set_session_meta<'a>(
        &'a self,
        params: SetSessionMetaParams,
    ) -> BoxFuture<'a, Result<MetaReceipt, MetaError>> {
        if self.fail_writes.load(Ordering::SeqCst) {
            return Box::pin(ready(Err(MetaError::Persist {
                name: params.name,
                reason: "injected session meta failure".to_owned(),
            })));
        }
        self.values().insert(
            (params.plugin_name.clone(), params.name.clone()),
            params.value.clone(),
        );
        let revision = self.record((
            params.plugin_name.clone(),
            params.name.clone(),
            params.value.clone(),
        ));
        let value = self.value(&params.plugin_name, &params.name);
        Box::pin(ready(Ok(fake_receipt(
            &params.session_id,
            &params.plugin_name,
            &params.name,
            value,
            MetadataEventSource::Set,
            revision,
        ))))
    }

    fn get_session_meta<'a>(
        &'a self,
        _session_id: &'a SessionId,
        plugin_name: &'a str,
        name: &'a str,
    ) -> BoxFuture<'a, Result<Option<MetaValue>, MetaError>> {
        Box::pin(ready(Ok(self.value(plugin_name, name))))
    }

    fn get_session_metas<'a>(
        &'a self,
        _session_id: &'a SessionId,
    ) -> BoxFuture<'a, Result<MetaSnapshot, MetaError>> {
        Box::pin(ready(Ok(self.values().clone())))
    }

    fn delete_session_meta_key<'a>(
        &'a self,
        params: DeleteSessionMetaParams,
    ) -> BoxFuture<'a, Result<MetaReceipt, MetaError>> {
        self.values()
            .remove(&(params.plugin_name.clone(), params.name.clone()));
        let revision = self.writes().len() as u64;
        Box::pin(ready(Ok(fake_receipt(
            &params.session_id,
            &params.plugin_name,
            &params.name,
            None,
            MetadataEventSource::Delete,
            revision,
        ))))
    }

    fn delete_session_meta<'a>(
        &'a self,
        _session_id: &'a SessionId,
    ) -> BoxFuture<'a, Result<(), MetaError>> {
        self.values().clear();
        Box::pin(ready(Ok(())))
    }
}

/// 测试用元数据门闩：只记录打开与关闭收尾，不参与并发控制。
#[derive(Default)]
pub struct CwdFakeLifecycle {
    generations: AtomicU64,
}

impl SessionMetaLifecycle for CwdFakeLifecycle {
    fn session_opened(&self, _session_id: &SessionId) -> u64 {
        self.generations.fetch_add(1, Ordering::SeqCst) + 1
    }

    fn begin_closing(&self, _session_id: &SessionId) -> Option<u64> {
        Some(self.generations.load(Ordering::SeqCst))
    }

    fn finish_closing<'a>(
        &'a self,
        _session_id: &'a SessionId,
        _generation: u64,
    ) -> BoxFuture<'a, ()> {
        Box::pin(ready(()))
    }
}

/// 把会话元数据替身发布为 `SessionMetaService`（插件接线测试用）。
pub struct FakeMetaServicePlugin;

impl Plugin for FakeMetaServicePlugin {
    type Config = Arc<CwdFakeMeta>;
    type Input = Arc<CwdFakeMeta>;
    type PrepareError = std::convert::Infallible;
    type ApplyError = ResourceError;

    fn name(&self) -> &str {
        SessionMetaService::NAME
    }

    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(config)
    }

    fn inject(&self, _input: &Self::Input) -> InjectSpec {
        InjectSpec::none()
    }

    async fn apply(&self, ctx: PluginRunContext, meta: &Self::Input) -> Result<(), ResourceError> {
        ctx.provide(Arc::new(SessionMetaService {
            lifecycle: Box::new(CwdFakeLifecycle::default()),
            api: Box::new((**meta).clone()),
        }))?;
        Ok(())
    }
}
