//! 会话消息的假服务：`FakeSession` 实现 `SessionApi`，支持读取消息和追加消息。
//!
//! 评估器和暂停验证器要读这次 Run 的会话消息来构造证据，Runtime 的 Loop 向会话写入消息。
//! 假件回答这两个问题：这个会话有哪些消息，追加进来了哪些消息。它记录读取的次数和传入的
//! 参数，让测试能断言“监听器读的是哪个修订”。
//!
//! 写入只实现了追加：其余会修改消息的操作与 goal 和 Loop 无关，假件不实现它们。
//!
//! 假件可 `Clone`，克隆共享同一份状态。

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use context_management_contracts::session::MessageExt;
use context_management_contracts::session::service::SessionService;
use context_management_contracts::session::session::{
    AppendMessageError, CloseReport, CreateSessionParams, CrossProjectResumeResult,
    DeleteMessageError, ExportResponse, ForkOptions, ForkOutcome, InsertMessageError,
    ListSessionsParams, Message, MessageId, MessageRange, MessageRevision, MessageView,
    MessageWriteError, ReplaceMessageError, ResetMessagesError, RewindMessageError, SessionContext,
    SessionDirectory, SessionError, SessionHandle, SessionInfo, SessionLogEntry, SessionResponse,
};
use context_management_contracts::transcript::AppendReceipt;
use context_management_contracts::{BoxFuture, CancellationToken, SessionId};

/// 会话消息替身：会话标识 → 消息列表。
#[derive(Clone)]
pub struct FakeSession {
    /// 共享状态；克隆只复制这个 `Arc`。
    state: Arc<SessionState>,
}

#[derive(Default)]
struct SessionState {
    /// 已登记的会话。
    sessions: Mutex<HashSet<SessionId>>,
    /// 每个会话的消息。
    messages: Mutex<HashMap<SessionId, Vec<Message>>>,
    /// 每个会话已经追加的条数；追加产生的修订号和消息标识从它得出。
    appended: Mutex<HashMap<SessionId, u64>>,
    /// 每次读取消息时传入的修订参数（`None` 表示读取最新修订）。
    reads: Mutex<Vec<Option<MessageRevision>>>,
    /// 每次读取消息时传入的会话标识。
    read_sessions: Mutex<Vec<SessionId>>,
    /// 为真时读取消息返回 `SessionError::Internal`：模拟会话服务读取出错。
    failing: AtomicBool,
    /// 为真时会话存在性查询返回 `SessionError::Internal`：模拟会话登记后端出错。
    failing_exists: AtomicBool,
    /// 读取消息的次数。
    read_count: AtomicUsize,
}

impl Default for FakeSession {
    fn default() -> Self {
        let mut sessions = HashSet::new();
        sessions.insert("s".into());
        Self {
            state: Arc::new(SessionState {
                sessions: Mutex::new(sessions),
                ..Default::default()
            }),
        }
    }
}

impl FakeSession {
    /// 构造一个登记了默认会话 `s`、但没有任何消息的替身。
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
            .sessions
            .lock()
            .expect("the fake session lock is not poisoned")
            .insert(session.clone());
        self.state
            .messages
            .lock()
            .expect("the fake session lock is not poisoned")
            .insert(session.clone(), messages);
    }

    /// 指定会话当前的全部消息，按写入顺序。
    pub fn messages_of(&self, session: &SessionId) -> Vec<Message> {
        self.state
            .messages
            .lock()
            .expect("the fake session lock is not poisoned")
            .get(session)
            .cloned()
            .unwrap_or_default()
    }

    /// 会话 `s` 的消息里，用户输入的条数。
    ///
    /// Loop 为每次 Run 写入一条用户消息，所以这个计数得到的是启动过的 Run 数。
    pub fn count_user_messages(&self) -> usize {
        self.messages_of(&"s".into())
            .iter()
            .filter(|message| matches!(message, Message::User(_)))
            .count()
    }

    /// 会话 `s` 的消息里，`meta` 的 `key` 等于 `value` 的条数。
    ///
    /// 插件生成的输入带有 `inputOrigin = system` 的标记，所以按它计数得到的是系统来源的输入数。
    pub fn count_of_meta(&self, key: &str, value: &str) -> usize {
        self.messages_of(&"s".into())
            .iter()
            .filter(|message| {
                message
                    .head()
                    .meta
                    .get(key)
                    .and_then(serde_json::Value::as_str)
                    == Some(value)
            })
            .count()
    }

    /// 之后的读取返回 `SessionError::Internal`。
    pub fn fail_reads(&self) {
        self.state.failing.store(true, Ordering::SeqCst);
    }

    /// 之后的会话存在性查询返回 `SessionError::Internal`。
    pub fn fail_session_exists(&self) {
        self.state.failing_exists.store(true, Ordering::SeqCst);
    }

    /// 读取消息的次数。
    pub fn reads(&self) -> usize {
        self.state.read_count.load(Ordering::SeqCst)
    }

    /// 指定会话已经追加的条数；没有追加过时是 0。
    fn appended_count(&self, session: &SessionId) -> u64 {
        self.state
            .appended
            .lock()
            .expect("the fake session lock is not poisoned")
            .get(session)
            .copied()
            .unwrap_or_default()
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
        session_id: &'a SessionId,
        _cwd: Option<std::path::PathBuf>,
        _parent_session_id: Option<&'a SessionId>,
    ) -> BoxFuture<'a, Result<SessionHandle, SessionError>> {
        Box::pin(async move {
            if self
                .state
                .sessions
                .lock()
                .expect("the fake session lock is not poisoned")
                .contains(session_id)
            {
                Ok(SessionHandle {
                    context: SessionContext {
                        session_id: session_id.clone(),
                        workspace: SessionDirectory::default(),
                        original_cwd: std::path::PathBuf::new(),
                        session_cwd: std::path::PathBuf::new(),
                        session_project_dir: std::path::PathBuf::new(),
                        parent_session_id: None,
                    },
                    generation: 1,
                })
            } else {
                Err(SessionError::NotFound)
            }
        })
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
        _reason: Option<context_management_contracts::session::SessionCloseReason>,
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
        let messages = self.messages_of(session_id);
        Ok(MessageView {
            revision: MessageRevision {
                revision_id: format!("fake-{}", self.appended_count(session_id)),
            },
            messages,
        })
    }

    /// 判断替身中是否登记了会话。
    fn session_exists<'a>(
        &'a self,
        session_id: &'a SessionId,
    ) -> BoxFuture<'a, Result<bool, SessionError>> {
        Box::pin(async move {
            if self.state.failing_exists.load(Ordering::SeqCst) {
                return Err(SessionError::Internal(
                    "the fake session existence lookup failed".to_owned(),
                ));
            }
            Ok(self
                .state
                .sessions
                .lock()
                .expect("the fake session lock is not poisoned")
                .contains(session_id))
        })
    }

    /// 追加一条消息。
    ///
    /// 与真实的会话服务一致：消息的 `uuid` 留空时由写入方补全，回执返回的就是这个值，所以会话
    /// 里的消息和回执指的是同一条记录。Loop 用回执里的标识记住这次 Run 的第一条消息，续推监听器
    /// 按它在会话里找到证据的起点。
    fn append_message<'a>(
        &'a self,
        session_id: &'a SessionId,
        message: Message,
        _expected_revision: Option<MessageRevision>,
    ) -> BoxFuture<'a, Result<AppendReceipt, AppendMessageError>> {
        Box::pin(async move {
            let revision = {
                let mut appended = self
                    .state
                    .appended
                    .lock()
                    .expect("the fake session lock is not poisoned");
                let count = appended.entry(session_id.clone()).or_default();
                *count += 1;
                *count
            };
            let mut message = message;
            if message.head().uuid.is_empty() {
                message.head_mut().uuid = format!("message-{revision}");
            }
            self.state
                .messages
                .lock()
                .expect("the fake session lock is not poisoned")
                .entry(session_id.clone())
                .or_default()
                .push(message);
            Ok(AppendReceipt {
                entry_seq: revision,
                revision,
                receipt_id: format!("{session_id}:{revision}"),
                uuid: format!("message-{revision}"),
            })
        })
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
