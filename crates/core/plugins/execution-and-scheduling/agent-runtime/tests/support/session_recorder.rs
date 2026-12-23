//! 记录追加消息的会话服务替身，供各测试目标共用；本目录不放 `#[test]`。
//!
//! 实现追加消息和当前消息修订读取；Loop 不应调用会话服务的其他操作，所以它们一旦被调用就直接 panic。

use context_management_contracts::session::service::SessionService;
use context_management_contracts::session::*;
use context_management_contracts::transcript::AppendReceipt;
use context_management_contracts::{BoxFuture, SessionId};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

/// 条数上限未设置时的取值：`usize` 的最大值，表示永不触及。
const NO_LIMIT: usize = usize::MAX;

/// 记录追加消息的会话服务替身。
#[derive(Clone)]
pub struct RecordingSessions {
    state: Arc<RecordingState>,
}

/// 替身的共享状态：已追加的消息，以及拒绝追加的条件。
struct RecordingState {
    /// 已成功追加的消息，按写入顺序。
    appended: std::sync::Mutex<Vec<Message>>,
    /// 为真时拒绝所有追加。
    refusing: AtomicBool,
    /// 已成功追加的条数。
    written: AtomicUsize,
    /// 写满这么多条之后拒绝追加。
    limit: AtomicUsize,
    /// 只拒绝第这么多条追加（从 1 开始）；它之后照常写入。用于让单条消息写入失败。
    refuse_at: AtomicUsize,
    /// 「单条拒绝」是否已经用掉：同一位置只拒绝一次。
    refused_at: AtomicBool,
    /// 每次追加之前先等待这么久；为零时不等待。
    delay: std::sync::Mutex<std::time::Duration>,
    /// 每次追加实际收到的预期修订，包括被拒绝的追加。
    expected_revisions: std::sync::Mutex<Vec<Option<MessageRevision>>>,
    /// 当前会话修订；条件追加成功时递增。
    revision: AtomicU64,
    /// 下一次读取返回后推进修订，模拟读取与追加之间的外部写入。
    race_next_read: AtomicBool,
    /// 在指定的读取调用返回后推进修订，便于把竞争安排到某个结算阶段。
    race_read_at: AtomicUsize,
    /// 已读取会话修订的次数。
    reads: AtomicUsize,
}

impl Default for RecordingSessions {
    fn default() -> Self {
        Self {
            state: Arc::new(RecordingState {
                appended: std::sync::Mutex::new(Vec::new()),
                refusing: AtomicBool::new(false),
                written: AtomicUsize::new(0),
                limit: AtomicUsize::new(NO_LIMIT),
                refuse_at: AtomicUsize::new(NO_LIMIT),
                refused_at: AtomicBool::new(false),
                delay: std::sync::Mutex::new(std::time::Duration::ZERO),
                expected_revisions: std::sync::Mutex::new(Vec::new()),
                revision: AtomicU64::new(0),
                race_next_read: AtomicBool::new(false),
                race_read_at: AtomicUsize::new(0),
                reads: AtomicUsize::new(0),
            }),
        }
    }
}

impl RecordingSessions {
    /// 按写入顺序返回已追加的消息。
    pub fn appended(&self) -> Vec<Message> {
        self.state.appended.lock().unwrap().clone()
    }

    /// 让之后的追加全部失败，用于检验写入失败时的结算。
    pub fn refuse_appends(&self) {
        self.state.refusing.store(true, Ordering::SeqCst);
    }

    /// 写满指定条数之后拒绝追加；用于只让某一种消息写入失败。
    pub fn refuse_appends_after(&self, written: usize) {
        self.state.limit.store(written, Ordering::SeqCst);
    }

    /// 只拒绝第 `position` 条追加（从 1 开始），它之后的追加照常成功。
    ///
    /// 用于"某一条消息写入失败、后续消息仍然要写"的场景：`refuse_appends_after` 会让它之后的
    /// 所有写入一起失败，分不清失败的影响面。
    pub fn refuse_append_at(&self, position: usize) {
        self.state.refuse_at.store(position, Ordering::SeqCst);
        self.state.refused_at.store(false, Ordering::SeqCst);
    }

    /// 返回每次追加实际收到的预期修订。
    pub fn expected_revisions(&self) -> Vec<Option<MessageRevision>> {
        self.state.expected_revisions.lock().unwrap().clone()
    }

    /// 下一次读取返回当前修订后立即推进它，模拟并发写入竞争。
    pub fn race_next_read(&self) {
        self.state.race_next_read.store(true, Ordering::SeqCst);
    }

    /// 在指定的读取调用返回后推进修订，模拟该阶段发生了一次并发追加。
    pub fn race_read_at(&self, read_number: usize) {
        self.state.race_read_at.store(read_number, Ordering::SeqCst);
    }

    /// 让之后的每次追加先等待 `delay`，用于检验写入超过时限时的结算。
    pub fn delay_appends(&self, delay: std::time::Duration) {
        *self.state.delay.lock().unwrap() = delay;
    }
}

/// 替身拒绝追加时返回的错误说明。
const REFUSED: &str = "session append refused by the test";

impl SessionApi for RecordingSessions {
    fn append_message<'a>(
        &'a self,
        session_id: &'a SessionId,
        message: Message,
        expected_revision: Option<MessageRevision>,
    ) -> BoxFuture<'a, Result<AppendReceipt, AppendMessageError>> {
        Box::pin(async move {
            let delay = *self.state.delay.lock().unwrap();
            if !delay.is_zero() {
                tokio::time::sleep(delay).await;
            }
            self.state
                .expected_revisions
                .lock()
                .unwrap()
                .push(expected_revision.clone());
            let actual = self.state.revision.load(Ordering::SeqCst).to_string();
            if let Some(expected) = expected_revision
                && expected.revision_id != actual
            {
                return Err(AppendMessageError::Write(
                    MessageWriteError::StaleRevision {
                        expected,
                        actual: MessageRevision {
                            revision_id: actual,
                        },
                    },
                ));
            }
            let written = self.state.written.load(Ordering::SeqCst);
            let over_limit = written >= self.state.limit.load(Ordering::SeqCst);
            // 「单条拒绝」只在目标位置生效一次，之后照常写入。
            let refuse_at = self.state.refuse_at.load(Ordering::SeqCst);
            let refuse_once = refuse_at != NO_LIMIT
                && written + 1 == refuse_at
                && !self.state.refused_at.swap(true, Ordering::SeqCst);
            if self.state.refusing.load(Ordering::SeqCst) || over_limit || refuse_once {
                return Err(AppendMessageError::Write(MessageWriteError::Internal(
                    REFUSED.into(),
                )));
            }
            let mut appended = self.state.appended.lock().unwrap();
            self.state.written.fetch_add(1, Ordering::SeqCst);
            let revision = self.state.revision.fetch_add(1, Ordering::SeqCst) + 1;
            // 与真实的会话服务一致：消息的 `uuid` 留空时由写入方补全，回执里的值就是补全后的
            // 那个，所以会话里的消息和回执指的是同一条记录。
            let mut message = message;
            message.head_mut().uuid = format!("message-{revision}");
            appended.push(message);
            Ok(AppendReceipt {
                entry_seq: revision,
                revision,
                receipt_id: format!("{session_id}:{revision}"),
                uuid: format!("message-{revision}"),
            })
        })
    }

    fn create_session(
        &self,
        _: CreateSessionParams,
    ) -> BoxFuture<'_, Result<SessionHandle, SessionError>> {
        unreachable!("the agent loop never creates a session")
    }

    fn open_session<'a>(
        &'a self,
        _: &'a SessionId,
        _: Option<std::path::PathBuf>,
        _: Option<&'a SessionId>,
    ) -> BoxFuture<'a, Result<SessionHandle, SessionError>> {
        unreachable!("the agent loop never opens a session")
    }

    fn get_cwd(&self, _: &SessionId) -> Result<std::path::PathBuf, SessionError> {
        Ok(std::env::temp_dir())
    }

    fn change_cwd(
        &self,
        _: &SessionId,
        _: std::path::PathBuf,
    ) -> Result<std::path::PathBuf, SessionError> {
        unreachable!("the agent loop never changes the working directory")
    }

    fn close_session<'a>(
        &'a self,
        _: &'a SessionId,
        _reason: Option<SessionCloseReason>,
    ) -> BoxFuture<'a, Result<CloseReport, SessionError>> {
        unreachable!("the agent loop never closes a session")
    }

    fn delete_session<'a>(&'a self, _: &'a SessionId) -> BoxFuture<'a, Result<(), SessionError>> {
        unreachable!("the agent loop never deletes a session")
    }

    fn reset_messages<'a>(
        &'a self,
        _: &'a SessionId,
    ) -> BoxFuture<'a, Result<SessionInfo, ResetMessagesError>> {
        unreachable!("the agent loop never resets messages")
    }

    fn get_session_messages(
        &self,
        _: &SessionId,
        _: Option<&MessageRevision>,
    ) -> Result<MessageView, SessionError> {
        let read_number = self.state.reads.fetch_add(1, Ordering::SeqCst) + 1;
        let revision = self.state.revision.load(Ordering::SeqCst);
        let view = MessageView {
            revision: MessageRevision {
                revision_id: revision.to_string(),
            },
            messages: self.appended(),
        };
        let race_at = self.state.race_read_at.load(Ordering::SeqCst);
        if self.state.race_next_read.swap(false, Ordering::SeqCst)
            || (race_at != 0 && race_at == read_number)
        {
            self.state.revision.fetch_add(1, Ordering::SeqCst);
        }
        Ok(view)
    }

    fn list_sessions(
        &self,
        _: ListSessionsParams,
    ) -> BoxFuture<'_, Result<Vec<SessionResponse>, SessionError>> {
        unreachable!("the agent loop never lists sessions")
    }

    fn get_session<'a>(
        &'a self,
        _: &'a SessionId,
    ) -> BoxFuture<'a, Result<SessionResponse, SessionError>> {
        unreachable!("the agent loop never reads session details")
    }

    fn agentic_session_search<'a>(
        &'a self,
        _: &'a str,
        _: &'a [SessionLogEntry],
        _: Option<core_contracts::CancellationToken>,
    ) -> BoxFuture<'a, Result<Vec<SessionLogEntry>, SessionError>> {
        unreachable!("the agent loop never searches sessions")
    }

    fn check_cross_project_resume(
        &self,
        _: &SessionId,
        _: &std::path::Path,
    ) -> Result<CrossProjectResumeResult, SessionError> {
        unreachable!("the agent loop never checks cross-project resume")
    }

    fn export_session<'a>(
        &'a self,
        _: &'a SessionId,
        _: Option<&'a str>,
    ) -> BoxFuture<'a, Result<ExportResponse, SessionError>> {
        unreachable!("the agent loop never exports a session")
    }

    fn replace_message<'a>(
        &'a self,
        _: &'a SessionId,
        _: MessageRange,
        _: Vec<Message>,
        _: Option<MessageRevision>,
    ) -> BoxFuture<'a, Result<AppendReceipt, ReplaceMessageError>> {
        unreachable!("the agent loop only appends messages")
    }

    fn insert_message<'a>(
        &'a self,
        _: &'a SessionId,
        _: Option<MessageId>,
        _: Vec<Message>,
        _: Option<MessageRevision>,
    ) -> BoxFuture<'a, Result<AppendReceipt, InsertMessageError>> {
        unreachable!("the agent loop only appends messages")
    }

    fn delete_message<'a>(
        &'a self,
        _: &'a SessionId,
        _: MessageRange,
        _: Option<MessageRevision>,
    ) -> BoxFuture<'a, Result<AppendReceipt, DeleteMessageError>> {
        unreachable!("the agent loop only appends messages")
    }

    fn rewind_message<'a>(
        &'a self,
        _: &'a SessionId,
        _: MessageId,
        _: Option<MessageRevision>,
    ) -> BoxFuture<'a, Result<AppendReceipt, RewindMessageError>> {
        unreachable!("the agent loop only appends messages")
    }
}

/// 把会话服务替身包装成可以发布到 Cordis 的服务。
pub fn session_service(sessions: RecordingSessions) -> SessionService {
    SessionService {
        api: Box::new(sessions),
    }
}
