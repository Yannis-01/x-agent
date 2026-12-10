//! 会话消息的假服务：`FakeSession` 实现 `SessionApi`，只支持读取预置的消息。
//!
//! 评估器和暂停验证器要读这次 Run 的会话消息来构造证据。假件只回答这一个问题：这个会话有哪些
//! 消息。它记录读取的次数和传入的参数，让测试能断言“监听器读的是哪个修订”。
//!
//! 假件可 `Clone`，克隆共享同一份状态。

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use context_management_contracts::session::service::SessionService;
use context_management_contracts::session::session::{
    AppendMessageError, CloseReport, CreateSessionParams, CrossProjectResumeResult,
    DeleteMessageError, ExportResponse, ForkOptions, ForkOutcome, InsertMessageError,
    ListSessionsParams, Message, MessageId, MessageRange, MessageRevision, MessageView,
    MessageWriteError, ReplaceMessageError, ResetMessagesError, RewindMessageError, SessionError,
    SessionHandle, SessionInfo, SessionLogEntry, SessionResponse,
};
use context_management_contracts::transcript::AppendReceipt;
use context_management_contracts::{BoxFuture, CancellationToken, SessionId};

/// 会话消息替身：会话标识 → 消息列表。
#[derive(Clone, Default)]
pub struct FakeSession {
    /// 共享状态；克隆只复制这个 `Arc`。
    state: Arc<SessionState>,
}

#[derive(Default)]
struct SessionState {
    /// 每个会话的消息。
    messages: Mutex<HashMap<SessionId, Vec<Message>>>,
    /// 每次读取消息时传入的修订参数（`None` 表示读取最新修订）。
    reads: Mutex<Vec<Option<MessageRevision>>>,
    /// 每次读取消息时传入的会话标识。
    read_sessions: Mutex<Vec<SessionId>>,
    /// 为真时读取消息返回 `SessionError::Internal`：模拟会话服务读取出错。
    failing: AtomicBool,
    /// 读取消息的次数。
    read_count: AtomicUsize,
}

impl FakeSession {
    /// 构造一个没有任何消息的空替身。
    pub fn new() -> Self {
        Self::default()
    }

    /// 预置会话 `s` 的消息。
    pub fn with_messages(self, messages: Vec<Message>) -> Self {
        self.set_messages(&"s".into(), messages);
        self
    }

    /// 预置指定会话的消息。
    pub fn set_messages(&self, session: &SessionId, messages: Vec<Message>) {
        self.state
            .messages
            .lock()
            .expect("the fake session lock is not poisoned")
            .insert(session.clone(), messages);
    }

    /// 之后的读取返回 `SessionError::Internal`。
    pub fn fail_reads(&self) {
        self.state.failing.store(true, Ordering::SeqCst);
    }

    /// 读取消息的次数。
    pub fn reads(&self) -> usize {
        self.state.read_count.load(Ordering::SeqCst)
    }

    /// 把这个替身包装成真实的会话服务句柄。
    pub fn service(&self) -> Arc<SessionService> {
        Arc::new(SessionService {
            api: Box::new(self.clone()),
        })
    }
}

/// 不支持的操作返回的错误：这些操作与读取消息无关，假件不实现它们。
fn unsupported() -> SessionError {
    SessionError::Internal(String::from(
        "the fake session does not support this operation",
    ))
}

/// 消息写入的公共失败原因，供不支持的操作返回。
fn unsupported_write() -> MessageWriteError {
    MessageWriteError::Internal(String::from(
        "the fake session does not support this operation",
    ))
}

impl context_management_contracts::session::session::SessionApi for FakeSession {
    fn create_session(
        &self,
        _params: CreateSessionParams,
    ) -> BoxFuture<'_, Result<SessionHandle, SessionError>> {
        Box::pin(async { Err(unsupported()) })
    }

    fn open_session<'a>(
        &'a self,
        _session_id: &'a SessionId,
        _cwd: Option<std::path::PathBuf>,
    ) -> BoxFuture<'a, Result<SessionHandle, SessionError>> {
        Box::pin(async { Err(unsupported()) })
    }

    fn get_cwd(&self, _session_id: &SessionId) -> Result<std::path::PathBuf, SessionError> {
        Err(unsupported())
    }

    fn change_cwd(
        &self,
        _session_id: &SessionId,
        _target_dir: std::path::PathBuf,
    ) -> Result<std::path::PathBuf, SessionError> {
        Err(unsupported())
    }

    fn close_session<'a>(
        &'a self,
        _session_id: &'a SessionId,
    ) -> BoxFuture<'a, Result<CloseReport, SessionError>> {
        Box::pin(async { Err(unsupported()) })
    }

    fn delete_session<'a>(
        &'a self,
        _session_id: &'a SessionId,
    ) -> BoxFuture<'a, Result<(), SessionError>> {
        Box::pin(async { Err(unsupported()) })
    }

    fn list_sessions(
        &self,
        _params: ListSessionsParams,
    ) -> BoxFuture<'_, Result<Vec<SessionResponse>, SessionError>> {
        Box::pin(async { Err(unsupported()) })
    }

    fn get_session<'a>(
        &'a self,
        _session_id: &'a SessionId,
    ) -> BoxFuture<'a, Result<SessionResponse, SessionError>> {
        Box::pin(async { Err(unsupported()) })
    }

    fn agentic_session_search<'a>(
        &'a self,
        _query: &'a str,
        _logs: &'a [SessionLogEntry],
        _signal: Option<CancellationToken>,
    ) -> BoxFuture<'a, Result<Vec<SessionLogEntry>, SessionError>> {
        Box::pin(async { Err(unsupported()) })
    }

    fn check_cross_project_resume(
        &self,
        _session_id: &SessionId,
        _new_cwd: &std::path::Path,
    ) -> Result<CrossProjectResumeResult, SessionError> {
        Err(unsupported())
    }

    fn export_session<'a>(
        &'a self,
        _session_id: &'a SessionId,
        _filename: Option<&'a str>,
    ) -> BoxFuture<'a, Result<ExportResponse, SessionError>> {
        Box::pin(async { Err(unsupported()) })
    }

    /// 读取会话的消息视图。读取失败开关打开时返回错误。
    fn get_session_messages(
        &self,
        session_id: &SessionId,
        revision: Option<&MessageRevision>,
    ) -> Result<MessageView, SessionError> {
        self.state
            .read_sessions
            .lock()
            .expect("the fake session lock is not poisoned")
            .push(session_id.clone());
        self.state
            .reads
            .lock()
            .expect("the fake session lock is not poisoned")
            .push(revision.cloned());
        self.state.read_count.fetch_add(1, Ordering::SeqCst);
        if self.state.failing.load(Ordering::SeqCst) {
            return Err(SessionError::Internal(
                "the fake session was scripted to fail this read".to_owned(),
            ));
        }
        let messages = self
            .state
            .messages
            .lock()
            .expect("the fake session lock is not poisoned")
            .get(session_id)
            .cloned()
            .unwrap_or_default();
        Ok(MessageView {
            revision: MessageRevision {
                revision_id: String::from("fake-1"),
            },
            messages,
        })
    }

    fn append_message<'a>(
        &'a self,
        _session_id: &'a SessionId,
        _message: Message,
        _expected_revision: Option<MessageRevision>,
    ) -> BoxFuture<'a, Result<AppendReceipt, AppendMessageError>> {
        Box::pin(async { Err(AppendMessageError::Write(unsupported_write())) })
    }

    fn replace_message<'a>(
        &'a self,
        _session_id: &'a SessionId,
        _range: MessageRange,
        _messages: Vec<Message>,
        _expected_revision: Option<MessageRevision>,
    ) -> BoxFuture<'a, Result<AppendReceipt, ReplaceMessageError>> {
        Box::pin(async { Err(ReplaceMessageError::Write(unsupported_write())) })
    }

    fn insert_message<'a>(
        &'a self,
        _session_id: &'a SessionId,
        _before_message_id: Option<MessageId>,
        _messages: Vec<Message>,
        _expected_revision: Option<MessageRevision>,
    ) -> BoxFuture<'a, Result<AppendReceipt, InsertMessageError>> {
        Box::pin(async { Err(InsertMessageError::Write(unsupported_write())) })
    }

    fn delete_message<'a>(
        &'a self,
        _session_id: &'a SessionId,
        _range: MessageRange,
        _expected_revision: Option<MessageRevision>,
    ) -> BoxFuture<'a, Result<AppendReceipt, DeleteMessageError>> {
        Box::pin(async { Err(DeleteMessageError::Write(unsupported_write())) })
    }

    fn rewind_message<'a>(
        &'a self,
        _session_id: &'a SessionId,
        _message_id: MessageId,
        _expected_revision: Option<MessageRevision>,
    ) -> BoxFuture<'a, Result<AppendReceipt, RewindMessageError>> {
        Box::pin(async { Err(RewindMessageError::Write(unsupported_write())) })
    }

    fn reset_messages<'a>(
        &'a self,
        _session_id: &'a SessionId,
    ) -> BoxFuture<'a, Result<SessionInfo, ResetMessagesError>> {
        Box::pin(async { Err(ResetMessagesError(unsupported_write())) })
    }
}
