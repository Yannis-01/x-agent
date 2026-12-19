//! 测试用会话服务替身：审批插件按必选依赖声明会话服务，单独挂载它时需要先发布该服务。
use context_management_contracts::session::service::SessionService;
use context_management_contracts::session::session::SessionApi;
use context_management_contracts::session::ConversationMessageExt;
use context_management_contracts::session::MessageExt;
use context_management_contracts::session::{
    AppendMessageError, CloseReport, ConversationMessage, CreateSessionParams,
    CrossProjectResumeResult, DeleteMessageError, ExportResponse, ForkError, InsertMessageError,
    ListSessionsParams, Message, MessageBlock, MessageId, MessageRange, MessageRevision, MessageView,
    MessageWriteError, ReplaceMessageError, ResetMessagesError, RewindMessageError,
    SessionCloseReason, SessionError, SessionHandle, SessionInfo, SessionLogEntry, SessionResponse,
};
use context_management_contracts::transcript::AppendReceipt;
use context_management_contracts::{BoxFuture, SessionId};
use cordis_plugin_sdk::{Context, InjectSpec, Plugin, PluginRunContext};
use core_contracts::ToolCallId;
use std::{
    convert::Infallible,
    sync::{Arc, Mutex},
};

/// 会话替身的宿主句柄；保持到进程结束，让依赖方持有的服务引用在测试期间一直有效。
static HOSTS: Mutex<Vec<cordis_plugin_sdk::FiberHandle>> = Mutex::new(Vec::new());

/// 会话替身追加过的消息；测试通过 [ppended_messages] 读取。
static APPENDED: Mutex<Vec<Message>> = Mutex::new(Vec::new());

/// 会话替身追加过的消息。
pub fn appended_messages() -> Vec<Message> {
    APPENDED.lock().unwrap().clone()
}

/// 清空已记录的追加消息。
pub fn clear_appended() {
    APPENDED.lock().unwrap().clear();
}

/// 只实现读取消息视图和追加消息的会话替身；其余操作返回不支持。
pub struct TestSessions {
    cwd: std::path::PathBuf,
}

fn unsupported() -> SessionError {
    SessionError::Internal("the fake session does not support this operation".into())
}

fn unsupported_write() -> MessageWriteError {
    MessageWriteError::SessionNotFound
}

impl SessionApi for TestSessions {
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
        _parent_session_id: Option<&'a SessionId>,
    ) -> BoxFuture<'a, Result<SessionHandle, SessionError>> {
        Box::pin(async { Err(unsupported()) })
    }

    fn get_cwd(&self, _session_id: &SessionId) -> Result<std::path::PathBuf, SessionError> {
        Ok(self.cwd.clone())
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
        _reason: Option<SessionCloseReason>,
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

    fn list_children<'a>(
        &'a self,
        _session_id: &'a SessionId,
    ) -> BoxFuture<'a, Result<Vec<SessionResponse>, ForkError>> {
        Box::pin(async { Err(ForkError::SessionNotFound) })
    }

    fn agentic_session_search<'a>(
        &'a self,
        _query: &'a str,
        _logs: &'a [SessionLogEntry],
        _signal: Option<context_management_contracts::CancellationToken>,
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

    fn get_session_messages(
        &self,
        _session_id: &SessionId,
        _revision: Option<&MessageRevision>,
    ) -> Result<MessageView, SessionError> {
        let mut message = Message::Assistant(ConversationMessage::new(vec![
            MessageBlock::ToolUse {
                id: ToolCallId::new("c-1"),
                name: "Bash".into(),
                input: serde_json::json!({ "command": "echo hello" }),
            },
        ]));
        message.head_mut().id = MessageId("m-2".into());
        Ok(MessageView {
            revision: MessageRevision {
                revision_id: String::new(),
            },
            messages: vec![message],
        })
    }

    fn append_message<'a>(
        &'a self,
        _session_id: &'a SessionId,
        message: Message,
        _expected_revision: Option<MessageRevision>,
    ) -> BoxFuture<'a, Result<AppendReceipt, AppendMessageError>> {
        APPENDED.lock().unwrap().push(message);
        Box::pin(async {
            Ok(AppendReceipt {
                entry_seq: 0,
                revision: 0,
                receipt_id: String::new(),
                uuid: String::new(),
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

/// 以普通插件发布会话服务，使它对依赖方的服务快照可见。
struct SessionPlugin;

impl Plugin for SessionPlugin {
    type Config = Arc<SessionService>;
    type Input = Arc<SessionService>;
    type PrepareError = Infallible;
    type ApplyError = std::io::Error;

    fn name(&self) -> &str {
        "test.permission-session"
    }

    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(config)
    }

    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none()
    }

    async fn apply(&self, ctx: PluginRunContext, sessions: &Self::Input) -> std::io::Result<()> {
        ctx.provide(sessions.clone())
            .map(|_| ())
            .map_err(std::io::Error::other)
    }
}

/// 先于审批插件挂载会话替身；重复挂载时复用已发布的服务。
pub async fn mount(root: &Context) {
    mount_at(root, std::env::temp_dir()).await;
}

/// 同 [`mount`]，但会话工作目录返回 `cwd`，供同时挂载权限插件的链路测试使用。
pub async fn mount_at(root: &Context, cwd: std::path::PathBuf) {
    if root.get::<SessionService>().is_ok() {
        return;
    }
    let handle = root
        .plugin(
            SessionPlugin,
            Arc::new(SessionService {
                api: Box::new(TestSessions { cwd }),
            }),
        )
        .await
        .unwrap();
    handle
    .ready()
    .await
    .unwrap();
    HOSTS.lock().unwrap().push(handle);
}
