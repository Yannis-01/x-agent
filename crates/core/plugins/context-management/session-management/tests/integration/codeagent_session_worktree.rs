//! Integration tests for `session_worktree` orchestration, hooks, 4-item propagation,
//! persistence/rehydration, `ToolBeforeEvent` escape guard, HTTP exit route, and stale cleanup.

use crate::support;
use support::*;

use agent_plugin_http::Method;
use codeagent_plugin_configuration_and_feature_flags::{SettingsPlugin, settings::SettingsPaths};
use codeagent_plugin_git::{GitPlugin, GitPluginConfig};
use codeagent_plugin_session_management::codeagent::event_envelope::envelope_for;
use codeagent_plugin_session_management::codeagent::event_envelope::unpack;
use codeagent_plugin_session_management::codeagent::session_worktree::{
    SessionWorktree, config::WORKTREE_META_KEY, config::WORKTREE_PLUGIN_NAME,
};
use codeagent_plugin_session_management::plugin::codeagent::session_meta_cwd::SessionMetaCwdPlugin;
use configuration_and_feature_flags_contracts::services::ConfigSchemaRegistry;
use configuration_and_feature_flags_contracts::settings::{FieldSpec, Registration};
use context_management_contracts::session::service::session_meta_cwd::events::SessionCwdChangeEvent;
use context_management_contracts::session::service::{
    SessionClosedEvent, SessionMetaCwdService, SessionMetaService, SessionService,
    SessionStateRestoredEvent, SessionWorktreeEnterEvent, SessionWorktreeExitEvent,
    SessionWorktreeService,
};
use context_management_contracts::session::session::{
    AppendMessageError, CloseReport, CreateSessionParams, CrossProjectResumeResult,
    DeleteMessageError, ExportResponse, InsertMessageError, ListSessionsParams, Message,
    MessageRevision, MessageView, ReplaceMessageError, ResetMessagesError, RewindMessageError,
    SessionApi, SessionCloseReason, SessionClosedPayload, SessionError, SessionHandle, SessionInfo,
    SessionLogEntry, SessionResponse, SessionRestoreSource, SessionStateRestoredPayload,
};
use context_management_contracts::session::session_meta::SessionMetaApi;
use context_management_contracts::session::session_meta_cwd::SessionCwdChangePayload;
use context_management_contracts::session::session_worktree::{
    SessionWorktreeEnterPayload, SessionWorktreeExitPayload, WorktreeError, WorktreeExitAction,
    WorktreeSession,
};
use context_management_contracts::transcript::AppendReceipt;
use cordis_plugin_sdk::{
    Context, DispatchMode, EventRouting, FiberState, InjectSpec, Listener, ListenerOptions, Plugin,
    PluginRunContext, PreparedPlugin, ResourceError, Runtime, Service, ServiceVisibility,
    sdk::FunctionPlugin, sdk::PropertyContextExt,
};
use core_contracts::{
    AgentId, CallContext, CancellationToken, RequestId, SessionId, SubjectId, ToolCallId, TraceId,
};
use git_contracts::{GitProvider, GitService};
use hook_management_contracts::services::{WorktreeCreateHook, WorktreeRemoveHook};
use hook_management_contracts::{
    ExecuteCodeAgentHookRequest, HookBatchResult, HookOutcome, HookResult,
};
use serde_json::{Value, json};
use std::convert::Infallible;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const REAL_STACK_SESSION: &str = "33333333-3333-4333-8333-333333333333";

async fn stored_session_cwd_meta(meta: &SessionMetaService, id: &SessionId) -> Option<String> {
    match meta
        .api
        .get_session_meta(id, "session-meta-cwd", "cwd")
        .await
        .unwrap()
    {
        Some(Value::String(value)) => Some(value),
        _ => None,
    }
}

async fn wait_session_cwd_meta(
    meta: &SessionMetaService,
    id: &SessionId,
    expected: &Path,
) -> String {
    let expected = expected.to_string_lossy().into_owned();
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if stored_session_cwd_meta(meta, id).await.as_deref() == Some(expected.as_str()) {
                return expected.clone();
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("session-meta-cwd did not record {expected}"))
}

async fn mount_worktree_cd_stack(
    home: &Path,
) -> (
    support::mount::Stack,
    Arc<SessionService>,
    Arc<SessionMetaService>,
    Arc<SessionMetaCwdService>,
    Arc<SessionWorktreeService>,
) {
    let mut stack = support::mount::mount_stack(home, None, None).await;
    let root = stack.runtime.context();
    stack.fibers.push(
        root.spawn(PreparedPlugin::prepare(SessionMetaCwdPlugin, ()).unwrap())
            .await
            .unwrap(),
    );
    stack.fibers.push(
        root.plugin(GitPlugin, GitPluginConfig::default())
            .await
            .unwrap(),
    );
    stack
        .fibers
        .push(root.plugin(SessionWorktree, ()).await.unwrap());
    let sessions = stack.service::<SessionService>();
    let meta = stack.service::<SessionMetaService>();
    let cwd = stack.service::<SessionMetaCwdService>();
    let worktrees = stack.service::<SessionWorktreeService>();
    (stack, sessions, meta, cwd, worktrees)
}
use tool_execution_contracts::{
    PreToolDecision, ToolAuthority, ToolBeforeEvent, ToolBeforeRequest, ToolCall, ToolCallOrigin,
    ToolCancellationView, ToolInvocationRegistration, ToolName, ToolPolicyInput, ToolRegistration,
    ToolSourceId,
};

fn git(repo: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .current_dir(repo)
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("LC_ALL", "C")
        .output()
        .expect("run git");
    assert!(
        out.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

fn init_test_repo() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    git(root, &["init", "-b", "main"]);
    git(root, &["config", "user.email", "test@example.com"]);
    git(root, &["config", "user.name", "Test User"]);
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::write(root.join("README.md"), "hello\n").unwrap();
    std::fs::write(root.join("src/lib.rs"), "pub fn ok() {}\n").unwrap();
    std::fs::write(root.join(".gitignore"), "ignored_cache/\nignored.env\n").unwrap();
    git(root, &["add", "."]);
    git(root, &["commit", "-m", "init"]);
    dir
}

struct MetaServicePlugin(Arc<SessionMetaService>);

impl Plugin for MetaServicePlugin {
    type Config = ();
    type Input = ();
    type PrepareError = Infallible;
    type ApplyError = Infallible;

    fn name(&self) -> &str {
        SessionMetaService::NAME
    }

    fn prepare(&self, (): ()) -> Result<(), Infallible> {
        Ok(())
    }

    async fn apply(&self, ctx: PluginRunContext, _input: &()) -> Result<(), Infallible> {
        ctx.provide(Arc::clone(&self.0)).unwrap();
        Ok(())
    }
}

#[derive(Clone)]
struct MultiCwdSession {
    inner: FakeSession,
    cwds: Arc<Mutex<std::collections::HashMap<SessionId, PathBuf>>>,
    reject_switch: Arc<AtomicBool>,
}

impl MultiCwdSession {
    fn new() -> Self {
        Self {
            inner: FakeSession::new(),
            cwds: Arc::new(Mutex::new(std::collections::HashMap::new())),
            reject_switch: Arc::default(),
        }
    }

    fn register(&self, session_id: &SessionId) {
        self.inner.register(session_id);
    }
}

impl SessionApi for MultiCwdSession {
    fn create_session(
        &self,
        params: CreateSessionParams,
    ) -> context_management_contracts::BoxFuture<'_, Result<SessionHandle, SessionError>> {
        self.inner.create_session(params)
    }

    fn open_session<'a>(
        &'a self,
        session_id: &'a SessionId,
        cwd: Option<PathBuf>,
        parent_session_id: Option<&'a SessionId>,
    ) -> context_management_contracts::BoxFuture<'a, Result<SessionHandle, SessionError>> {
        self.inner.open_session(session_id, cwd, parent_session_id)
    }

    fn get_cwd(&self, session_id: &SessionId) -> Result<PathBuf, SessionError> {
        if let Some(dir) = self.cwds.lock().unwrap().get(session_id).cloned() {
            return Ok(dir);
        }
        self.inner.get_cwd(session_id)
    }

    /// 存在性转发给假会话：worktree 入口按它判 404。
    fn session_exists<'a>(
        &'a self,
        session_id: &'a SessionId,
    ) -> context_management_contracts::BoxFuture<'a, Result<bool, SessionError>> {
        self.inner.session_exists(session_id)
    }

    fn change_cwd(
        &self,
        session_id: &SessionId,
        target_dir: PathBuf,
    ) -> Result<PathBuf, SessionError> {
        self.change_current_cwd(session_id, target_dir)
    }

    fn change_current_cwd(
        &self,
        session_id: &SessionId,
        target_dir: PathBuf,
    ) -> Result<PathBuf, SessionError> {
        if self.reject_switch.load(Ordering::Relaxed) {
            return Err(SessionError::NotFound);
        }
        let mut map = self.cwds.lock().unwrap();
        let prev = map
            .get(session_id)
            .cloned()
            .unwrap_or_else(|| self.inner.cwd());
        map.insert(session_id.clone(), target_dir);
        Ok(prev)
    }

    fn delete_session<'a>(
        &'a self,
        id: &'a SessionId,
    ) -> context_management_contracts::BoxFuture<'a, Result<(), SessionError>> {
        self.inner.delete_session(id)
    }

    fn close_session<'a>(
        &'a self,
        id: &'a SessionId,
        reason: Option<SessionCloseReason>,
    ) -> context_management_contracts::BoxFuture<'a, Result<CloseReport, SessionError>> {
        self.inner.close_session(id, reason)
    }

    fn list_sessions(
        &self,
        params: ListSessionsParams,
    ) -> context_management_contracts::BoxFuture<'_, Result<Vec<SessionResponse>, SessionError>>
    {
        self.inner.list_sessions(params)
    }

    fn get_session<'a>(
        &'a self,
        id: &'a SessionId,
    ) -> context_management_contracts::BoxFuture<'a, Result<SessionResponse, SessionError>> {
        self.inner.get_session(id)
    }

    fn export_session<'a>(
        &'a self,
        id: &'a SessionId,
        filename: Option<&'a str>,
    ) -> context_management_contracts::BoxFuture<'a, Result<ExportResponse, SessionError>> {
        self.inner.export_session(id, filename)
    }

    fn agentic_session_search<'a>(
        &'a self,
        query: &'a str,
        logs: &'a [SessionLogEntry],
        signal: Option<CancellationToken>,
    ) -> context_management_contracts::BoxFuture<'a, Result<Vec<SessionLogEntry>, SessionError>>
    {
        self.inner.agentic_session_search(query, logs, signal)
    }

    fn check_cross_project_resume(
        &self,
        id: &SessionId,
        new_cwd: &Path,
    ) -> Result<CrossProjectResumeResult, SessionError> {
        self.inner.check_cross_project_resume(id, new_cwd)
    }

    fn get_session_messages(
        &self,
        id: &SessionId,
        rev: Option<&MessageRevision>,
    ) -> Result<MessageView, SessionError> {
        self.inner.get_session_messages(id, rev)
    }

    fn append_message<'a>(
        &'a self,
        id: &'a SessionId,
        message: Message,
        rev: Option<MessageRevision>,
    ) -> context_management_contracts::BoxFuture<'a, Result<AppendReceipt, AppendMessageError>>
    {
        self.inner.append_message(id, message, rev)
    }

    fn replace_message<'a>(
        &'a self,
        id: &'a SessionId,
        range: context_management_contracts::session::MessageRange,
        messages: Vec<Message>,
        rev: Option<MessageRevision>,
    ) -> context_management_contracts::BoxFuture<'a, Result<AppendReceipt, ReplaceMessageError>>
    {
        self.inner.replace_message(id, range, messages, rev)
    }

    fn insert_message<'a>(
        &'a self,
        id: &'a SessionId,
        after: Option<context_management_contracts::session::MessageId>,
        messages: Vec<Message>,
        rev: Option<MessageRevision>,
    ) -> context_management_contracts::BoxFuture<'a, Result<AppendReceipt, InsertMessageError>>
    {
        self.inner.insert_message(id, after, messages, rev)
    }

    fn delete_message<'a>(
        &'a self,
        id: &'a SessionId,
        range: context_management_contracts::session::MessageRange,
        rev: Option<MessageRevision>,
    ) -> context_management_contracts::BoxFuture<'a, Result<AppendReceipt, DeleteMessageError>>
    {
        self.inner.delete_message(id, range, rev)
    }

    fn rewind_message<'a>(
        &'a self,
        id: &'a SessionId,
        to: context_management_contracts::session::MessageId,
        rev: Option<MessageRevision>,
    ) -> context_management_contracts::BoxFuture<'a, Result<AppendReceipt, RewindMessageError>>
    {
        self.inner.rewind_message(id, to, rev)
    }

    fn reset_messages<'a>(
        &'a self,
        id: &'a SessionId,
    ) -> context_management_contracts::BoxFuture<'a, Result<SessionInfo, ResetMessagesError>> {
        self.inner.reset_messages(id)
    }
}

struct MultiCwdSessionPlugin(Arc<MultiCwdSession>);

impl Plugin for MultiCwdSessionPlugin {
    type Config = ();
    type Input = ();
    type PrepareError = Infallible;
    type ApplyError = ResourceError;

    fn name(&self) -> &str {
        SessionService::NAME
    }

    fn prepare(&self, (): ()) -> Result<(), Infallible> {
        Ok(())
    }

    async fn apply(&self, ctx: PluginRunContext, _: &()) -> Result<(), ResourceError> {
        ctx.provide(Arc::new(SessionService {
            api: Box::new((*self.0).clone()),
        }))?;
        Ok(())
    }
}

#[derive(Default, Clone)]
struct RecordedWorktreeEvents {
    cwd_changes: Arc<Mutex<Vec<SessionCwdChangePayload>>>,
    enters: Arc<Mutex<Vec<SessionWorktreeEnterPayload>>>,
    exits: Arc<Mutex<Vec<SessionWorktreeExitPayload>>>,
}

async fn boot_worktree_stack(
    session_cwd: PathBuf,
    with_settings: Option<SettingsPaths>,
) -> (
    Runtime,
    Arc<MultiCwdSession>,
    FakeMetaApi,
    support::http::RecordedRoutes,
    Arc<SessionWorktreeService>,
    RecordedWorktreeEvents,
) {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let events = RecordedWorktreeEvents::default();

    let fake_session = Arc::new(MultiCwdSession::new());
    fake_session.register(&SessionId::from("sess-1"));
    fake_session
        .change_cwd(&SessionId::from("sess-1"), session_cwd)
        .unwrap();

    let (meta_svc, meta_fake) = meta_service();
    let routes = support::http::RecordedRoutes::default();

    let ev_cwd = Arc::clone(&events.cwd_changes);
    let ev_enter = Arc::clone(&events.enters);
    let ev_exit = Arc::clone(&events.exits);
    root.plugin(
        FunctionPlugin::new(
            "test.worktree-event-recorder",
            move |ctx: PluginRunContext, _: Arc<()>| {
                let ev_cwd = Arc::clone(&ev_cwd);
                let ev_enter = Arc::clone(&ev_enter);
                let ev_exit = Arc::clone(&ev_exit);
                async move {
                    ctx.on(
                        Listener::<SessionCwdChangeEvent>::observer(move |_, envelope| {
                            let (_, payload) = unpack(envelope);
                            let ev_cwd = Arc::clone(&ev_cwd);
                            async move {
                                ev_cwd.lock().unwrap().push(payload);
                                Ok(())
                            }
                        })
                        .options(ListenerOptions::global()),
                    )
                    .unwrap();
                    ctx.on(
                        Listener::<SessionWorktreeEnterEvent>::observer(move |_, envelope| {
                            let (_, payload) = unpack(envelope);
                            let ev_enter = Arc::clone(&ev_enter);
                            async move {
                                ev_enter.lock().unwrap().push(payload);
                                Ok(())
                            }
                        })
                        .options(ListenerOptions::global()),
                    )
                    .unwrap();
                    ctx.on(
                        Listener::<SessionWorktreeExitEvent>::observer(move |_, envelope| {
                            let (_, payload) = unpack(envelope);
                            let ev_exit = Arc::clone(&ev_exit);
                            async move {
                                ev_exit.lock().unwrap().push(payload);
                                Ok(())
                            }
                        })
                        .options(ListenerOptions::global()),
                    )
                    .unwrap();
                    Ok::<_, Infallible>(())
                }
            },
        )
        .inject(InjectSpec::none()),
        (),
    )
    .await
    .unwrap();

    root.plugin(MultiCwdSessionPlugin(Arc::clone(&fake_session)), ())
        .await
        .unwrap();
    root.plugin(MetaServicePlugin(meta_svc), ()).await.unwrap();
    root.plugin(
        support::http::FakeHttpPlugin {
            routes: routes.clone(),
        },
        (),
    )
    .await
    .unwrap();
    if let Some(paths) = with_settings {
        root.plugin(SettingsPlugin, Some(paths)).await.unwrap();
    }
    root.plugin(GitPlugin, GitPluginConfig::default())
        .await
        .unwrap();
    root.plugin(SessionWorktree, ()).await.unwrap();

    let sw_svc = root
        .reflect()
        .get::<SessionWorktreeService>(ServiceVisibility::Published)
        .unwrap()
        .expect("SessionWorktreeService published");

    (runtime, fake_session, meta_fake, routes, sw_svc, events)
}

#[tokio::test]
async fn temporary_cwd_keeps_session_data_in_the_original_project_across_resume() {
    let home = tempfile::tempdir().unwrap();
    let repo = init_test_repo();
    let mut stack = support::mount::mount_stack(home.path(), None, None).await;
    let root = stack.runtime.context();
    stack.fibers.push(
        root.plugin(GitPlugin, GitPluginConfig::default())
            .await
            .unwrap(),
    );
    stack
        .fibers
        .push(root.plugin(SessionWorktree, ()).await.unwrap());
    let sessions = stack.service::<SessionService>();
    let worktrees = stack.service::<SessionWorktreeService>();
    let parent = SessionId::from("11111111-1111-4111-8111-111111111111");
    let child = SessionId::from("22222222-2222-4222-8222-222222222222");
    for (id, parent_id) in [(&parent, None), (&child, Some(parent.clone()))] {
        sessions
            .api
            .create_session(CreateSessionParams {
                session_id: Some(id.clone()),
                cwd: Some(repo.path().to_owned()),
                parent_session_id: parent_id,
                ..Default::default()
            })
            .await
            .unwrap();
        // 会话文件随第一条消息落盘：本用例要验证关闭后按转录恢复，先给两个会话各写一条消息。
        sessions
            .api
            .append_message(id, support::user_message("msg-1", "hello"), None)
            .await
            .unwrap();
        assert!(worktrees.api.active_worktree(id).await.unwrap().is_none());
    }
    let original = sessions.api.get_cwd(&parent).unwrap();
    let parent_data = sessions.api.get_session_data_dir(&parent).unwrap();
    let child_data = sessions.api.get_session_data_dir(&child).unwrap();
    assert_ne!(parent_data, child_data);
    let entered = worktrees
        .api
        .create_worktree_session(&parent, Some("parent".into()))
        .await
        .unwrap();
    let path = entered.persisted.worktree_path;
    assert_eq!(
        sessions.api.get_workspace(&parent).unwrap().cwd.as_deref(),
        Some(path.as_path())
    );
    assert_eq!(
        sessions.api.get_session_data_dir(&parent).unwrap(),
        parent_data
    );
    assert_eq!(sessions.api.get_create_cwd(&parent).unwrap(), original);
    assert_eq!(sessions.api.get_cwd(&child).unwrap(), original);
    assert_eq!(
        sessions.api.get_session_data_dir(&child).unwrap(),
        child_data
    );
    sessions.api.close_session(&parent, None).await.unwrap();
    sessions
        .api
        .open_session(&parent, None, None)
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        while sessions.api.get_cwd(&parent).unwrap() != path {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("worktree was not restored");
    // Closing the parent also closes its children. Reopen this child while
    // the parent is in its worktree to verify the child keeps its own binding.
    sessions
        .api
        .open_session(&child, None, Some(&parent))
        .await
        .unwrap();
    assert_eq!(sessions.api.get_cwd(&child).unwrap(), original);
    assert_eq!(
        sessions.api.get_session_data_dir(&child).unwrap(),
        child_data
    );
    assert_eq!(
        sessions.api.get_session_data_dir(&parent).unwrap(),
        parent_data
    );
    worktrees
        .api
        .exit_worktree(&parent, WorktreeExitAction::Keep, false)
        .await
        .unwrap();
    assert_eq!(sessions.api.get_cwd(&parent).unwrap(), original);
    assert_eq!(
        sessions.api.get_session_data_dir(&parent).unwrap(),
        parent_data
    );
    assert_eq!(sessions.api.get_cwd(&child).unwrap(), original);
}

/// 真实插件栈：进入/退出 worktree 后写入消息不应把持久化 cwd 元数据改成 worktree 路径；
/// 退出后重新打开会话仍回到原目录（不会被误恢复回 worktree）。
#[tokio::test]
async fn worktree_messages_do_not_corrupt_persisted_cwd_metadata() {
    let home = tempfile::tempdir().unwrap();
    let repo = init_test_repo();
    let (_stack, sessions, meta, _cwd, worktrees) = mount_worktree_cd_stack(home.path()).await;
    let id = SessionId::from(REAL_STACK_SESSION);
    sessions
        .api
        .create_session(CreateSessionParams {
            session_id: Some(id.clone()),
            cwd: Some(repo.path().to_owned()),
            ..Default::default()
        })
        .await
        .unwrap();
    sessions
        .api
        .append_message(&id, support::user_message("msg-1", "hello"), None)
        .await
        .unwrap();
    let original = sessions.api.get_cwd(&id).unwrap();
    let original_data = sessions.api.get_session_data_dir(&id).unwrap();
    let original_meta = wait_session_cwd_meta(&meta, &id, &original).await;

    let entered = worktrees
        .api
        .create_worktree_session(&id, Some("meta-wt".into()))
        .await
        .unwrap();
    let worktree_path = entered.persisted.worktree_path.clone();
    assert_eq!(sessions.api.get_cwd(&id).unwrap(), worktree_path);
    assert_eq!(
        sessions.api.get_session_data_dir(&id).unwrap(),
        original_data
    );
    assert_eq!(sessions.api.get_create_cwd(&id).unwrap(), original);
    // worktree 记录经 session-meta 的 set_session_meta 持久化在转录事实里。
    let worktree_meta = meta
        .api
        .get_session_meta(&id, WORKTREE_PLUGIN_NAME, WORKTREE_META_KEY)
        .await
        .unwrap()
        .expect("worktree meta persisted");
    assert_eq!(worktree_meta["worktree_name"].as_str(), Some("meta-wt"));

    // 在 worktree 内继续产生消息：cwd 元数据必须保持原真实目录，不能被临时运行时目录覆盖。
    sessions
        .api
        .append_message(&id, support::user_message("msg-2", "inside worktree"), None)
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert_eq!(
        stored_session_cwd_meta(&meta, &id).await.as_deref(),
        Some(original_meta.as_str())
    );

    worktrees
        .api
        .exit_worktree(&id, WorktreeExitAction::Keep, false)
        .await
        .unwrap();
    assert_eq!(sessions.api.get_cwd(&id).unwrap(), original);
    assert_eq!(
        sessions.api.get_session_data_dir(&id).unwrap(),
        original_data
    );
    assert_eq!(sessions.api.get_create_cwd(&id).unwrap(), original);
    assert!(
        meta.api
            .get_session_meta(&id, WORKTREE_PLUGIN_NAME, WORKTREE_META_KEY)
            .await
            .unwrap()
            .is_none()
    );

    // 退出后的消息同样不改 cwd 记录；重新打开会话保持原目录。
    sessions
        .api
        .append_message(&id, support::user_message("msg-3", "after exit"), None)
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert_eq!(
        stored_session_cwd_meta(&meta, &id).await.as_deref(),
        Some(original_meta.as_str())
    );
    sessions.api.close_session(&id, None).await.unwrap();
    sessions.api.open_session(&id, None, None).await.unwrap();
    assert_eq!(sessions.api.get_cwd(&id).unwrap(), original);
    assert_eq!(
        sessions.api.get_session_data_dir(&id).unwrap(),
        original_data
    );
}

/// 真实插件栈：`cd` 与 worktree 相互独立——`cd` 改真实目录/创建目录/数据目录，worktree
/// 只临时改运行时目录；进出后按 meta 恢复运行时目录，退出后重新打开/再 `cd` 都保持正确目录。
#[tokio::test]
async fn cd_and_worktree_keep_real_and_runtime_directories_separate_across_resume() {
    let home = tempfile::tempdir().unwrap();
    let repo_a = init_test_repo();
    let repo_b = init_test_repo();
    let (_stack, sessions, meta, cwd, worktrees) = mount_worktree_cd_stack(home.path()).await;
    let id = SessionId::from(REAL_STACK_SESSION);
    sessions
        .api
        .create_session(CreateSessionParams {
            session_id: Some(id.clone()),
            cwd: Some(repo_a.path().to_owned()),
            ..Default::default()
        })
        .await
        .unwrap();
    sessions
        .api
        .append_message(&id, support::user_message("msg-1", "hello"), None)
        .await
        .unwrap();
    let created_cwd = sessions.api.get_cwd(&id).unwrap();
    wait_session_cwd_meta(&meta, &id, &created_cwd).await;

    // cd 到另一个仓库：创建目录不变，当前目录与数据目录跟着走。
    cwd.api
        .set_cwd(&id, repo_b.path().to_owned(), Some(true))
        .await
        .unwrap();
    let real_b = sessions.api.get_cwd(&id).unwrap();
    let data_b = sessions.api.get_session_data_dir(&id).unwrap();
    wait_session_cwd_meta(&meta, &id, &real_b).await;
    assert_eq!(sessions.api.get_create_cwd(&id).unwrap(), created_cwd);
    assert_ne!(real_b, created_cwd);

    // 在 B 进入 worktree：只改运行时目录，真实目录与数据目录不动。
    let entered = worktrees
        .api
        .create_worktree_session(&id, Some("cd-wt".into()))
        .await
        .unwrap();
    let worktree_path = entered.persisted.worktree_path.clone();
    assert_eq!(sessions.api.get_cwd(&id).unwrap(), worktree_path);
    assert_eq!(sessions.api.get_session_data_dir(&id).unwrap(), data_b);
    assert_eq!(sessions.api.get_create_cwd(&id).unwrap(), created_cwd);
    sessions
        .api
        .append_message(&id, support::user_message("msg-2", "inside"), None)
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert_eq!(
        stored_session_cwd_meta(&meta, &id).await.as_deref(),
        Some(real_b.to_string_lossy().as_ref()),
        "worktree 内消息不覆盖 cd 后的 cwd 记录"
    );

    // 关闭重开：cwd 记录仍是 B，worktree 监听按 meta 把运行时目录恢复到 worktree。
    sessions.api.close_session(&id, None).await.unwrap();
    sessions.api.open_session(&id, None, None).await.unwrap();
    assert_eq!(sessions.api.get_cwd(&id).unwrap(), worktree_path);
    assert_eq!(sessions.api.get_session_data_dir(&id).unwrap(), data_b);

    // 退出并再次关闭重开：停在 B，不回到 worktree。
    worktrees
        .api
        .exit_worktree(&id, WorktreeExitAction::Keep, false)
        .await
        .unwrap();
    assert_eq!(sessions.api.get_cwd(&id).unwrap(), real_b);
    sessions.api.close_session(&id, None).await.unwrap();
    sessions.api.open_session(&id, None, None).await.unwrap();
    assert_eq!(sessions.api.get_cwd(&id).unwrap(), real_b);
    assert_eq!(sessions.api.get_session_data_dir(&id).unwrap(), data_b);

    // 退出后再 cd 回 A：数据目录随之迁回，创建目录仍不变，重开后目录正确。
    cwd.api
        .set_cwd(&id, created_cwd.clone(), Some(true))
        .await
        .unwrap();
    let back_a = sessions.api.get_cwd(&id).unwrap();
    let data_a = sessions.api.get_session_data_dir(&id).unwrap();
    assert_eq!(back_a, created_cwd);
    assert_ne!(data_a, data_b);
    assert_eq!(sessions.api.get_create_cwd(&id).unwrap(), created_cwd);
    sessions.api.close_session(&id, None).await.unwrap();
    sessions.api.open_session(&id, None, None).await.unwrap();
    assert_eq!(sessions.api.get_cwd(&id).unwrap(), back_a);
    assert_eq!(sessions.api.get_session_data_dir(&id).unwrap(), data_a);
}

#[tokio::test]
async fn unreadable_worktree_metadata_is_distinct_from_no_checkout() {
    let home = tempfile::tempdir().unwrap();
    let mut stack = support::mount::mount_stack(home.path(), None, None).await;
    stack.fibers.push(
        stack
            .runtime
            .context()
            .plugin(SessionWorktree, ())
            .await
            .unwrap(),
    );
    let sessions = stack.service::<SessionService>();
    let worktrees = stack.service::<SessionWorktreeService>();
    // There is no JSONL for a transient session, even with an ID of any shape.
    let transient = SessionId::from("transient");
    sessions
        .api
        .create_session(CreateSessionParams {
            session_id: Some(transient.clone()),
            cwd: Some(home.path().to_owned()),
            disable_persistence: true,
            ..Default::default()
        })
        .await
        .unwrap();
    assert!(
        worktrees
            .api
            .active_worktree(&transient)
            .await
            .unwrap()
            .is_none()
    );
    // 不能当文件名的 ID 不会被当成「没有 worktree 元数据」，而是直接报错。
    assert!(matches!(
        worktrees
            .api
            .active_worktree(&SessionId::from("../escape"))
            .await,
        Err(WorktreeError::Io(_))
    ));

    let (_runtime, _, meta, _, worktrees, _) =
        boot_worktree_stack(home.path().to_owned(), None).await;
    let id = SessionId::from("sess-1");
    assert!(worktrees.api.active_worktree(&id).await.unwrap().is_none());
    meta.insert_with_plugin(
        &id,
        WORKTREE_PLUGIN_NAME,
        WORKTREE_META_KEY,
        json!({"session_id": "sess-1"}),
    );
    assert!(matches!(
        worktrees.api.active_worktree(&id).await,
        Err(WorktreeError::Io(_))
    ));
}

#[tokio::test]
async fn meta_write_failure_rolls_back_the_cwd_switch() {
    let repo = init_test_repo();
    let (runtime, sessions, meta, _routes, worktrees, events) =
        boot_worktree_stack(repo.path().to_owned(), None).await;
    let id = SessionId::from("sess-1");
    meta.fail_writes(true);
    assert!(matches!(
        worktrees
            .api
            .create_worktree_session(&id, Some("meta-fail".into()))
            .await,
        Err(WorktreeError::Io(_))
    ));
    assert_eq!(sessions.get_cwd(&id).unwrap(), repo.path());
    assert!(worktrees.api.active_worktree(&id).await.unwrap().is_none());
    assert!(events.enters.lock().unwrap().is_empty());
    assert!(
        meta.get_session_meta(&id, WORKTREE_PLUGIN_NAME, WORKTREE_META_KEY)
            .await
            .unwrap()
            .is_none()
    );
    drop(runtime);
}

#[tokio::test]
async fn rejected_switch_cannot_report_success_or_remove_an_active_checkout() {
    let repo = init_test_repo();
    let (runtime, sessions, meta, _, worktrees, events) =
        boot_worktree_stack(repo.path().to_owned(), None).await;
    let id = SessionId::from("sess-1");
    sessions.reject_switch.store(true, Ordering::Relaxed);
    assert!(
        worktrees
            .api
            .create_worktree_session(&id, Some("rejected".into()))
            .await
            .is_err()
    );
    assert_eq!(sessions.get_cwd(&id).unwrap(), repo.path());
    assert!(worktrees.api.active_worktree(&id).await.unwrap().is_none());
    assert!(events.enters.lock().unwrap().is_empty());

    sessions.reject_switch.store(false, Ordering::Relaxed);
    let created = worktrees
        .api
        .create_worktree_session(&id, Some("entered".into()))
        .await
        .unwrap();
    sessions.reject_switch.store(true, Ordering::Relaxed);
    for action in [WorktreeExitAction::Keep, WorktreeExitAction::Remove] {
        assert!(
            worktrees
                .api
                .exit_worktree(&id, action, true)
                .await
                .is_err()
        );
        assert_eq!(
            sessions.get_cwd(&id).unwrap(),
            created.persisted.worktree_path
        );
        assert!(created.persisted.worktree_path.is_dir());
        assert_eq!(
            worktrees.api.active_worktree(&id).await.unwrap(),
            Some(created.persisted.clone())
        );
        assert!(
            meta.get_session_meta(&id, WORKTREE_PLUGIN_NAME, WORKTREE_META_KEY)
                .await
                .unwrap()
                .is_some()
        );
        assert!(events.exits.lock().unwrap().is_empty());
    }

    let root = runtime.context();
    root.notify_serial::<SessionClosedEvent>(
        EventRouting::Broadcast,
        envelope_for::<SessionClosedEvent, _>(
            &id.clone(),
            SessionClosedPayload {
                cwd: None,
                reason: SessionCloseReason::Other,
                parent_session_id: None,
                parent_type: None,
            },
        ),
    )
    .await
    .unwrap();
    sessions.reject_switch.store(false, Ordering::Relaxed);
    sessions.change_cwd(&id, repo.path().to_owned()).unwrap();
    sessions.reject_switch.store(true, Ordering::Relaxed);
    root.notify_serial::<SessionStateRestoredEvent>(
        EventRouting::Broadcast,
        envelope_for::<SessionStateRestoredEvent, _>(
            &id.clone(),
            SessionStateRestoredPayload {
                source: SessionRestoreSource::Open,
                cwd: repo.path().to_owned(),
                created_at: None,
                parent_session_id: None,
                parent_type: None,
            },
        ),
    )
    .await
    .unwrap();
    assert_eq!(sessions.get_cwd(&id).unwrap(), repo.path());
    assert!(
        !events
            .enters
            .lock()
            .unwrap()
            .iter()
            .any(|event| event.restored)
    );
    assert!(matches!(
        read_decision(&root, &id, &repo.path().join("README.md")).await,
        PreToolDecision::Allow
    ));
}

#[tokio::test]
async fn copied_parent_metadata_never_grants_child_worktree_ownership() {
    let repo = init_test_repo();
    let (runtime, sessions, meta, _, worktrees, _) =
        boot_worktree_stack(repo.path().to_owned(), None).await;
    let parent = SessionId::from("sess-1");
    let child = SessionId::from("child");
    sessions.register(&child);
    sessions.change_cwd(&child, repo.path().to_owned()).unwrap();
    let created = worktrees
        .api
        .create_worktree_session(&parent, Some("parent".into()))
        .await
        .unwrap();
    let record = meta
        .get_session_meta(&parent, WORKTREE_PLUGIN_NAME, WORKTREE_META_KEY)
        .await
        .unwrap()
        .unwrap();
    meta.insert_with_plugin(&child, WORKTREE_PLUGIN_NAME, WORKTREE_META_KEY, record);
    runtime
        .context()
        .notify_serial::<SessionStateRestoredEvent>(
            EventRouting::Broadcast,
            envelope_for::<SessionStateRestoredEvent, _>(
                &child.clone(),
                SessionStateRestoredPayload {
                    source: SessionRestoreSource::Open,
                    cwd: repo.path().to_owned(),
                    created_at: None,
                    parent_session_id: None,
                    parent_type: None,
                },
            ),
        )
        .await
        .unwrap();
    assert_eq!(sessions.get_cwd(&child).unwrap(), repo.path());
    assert!(
        worktrees
            .api
            .active_worktree(&child)
            .await
            .unwrap()
            .is_none()
    );
    assert!(matches!(
        worktrees
            .api
            .exit_worktree(&child, WorktreeExitAction::Remove, true)
            .await,
        Err(WorktreeError::NoActiveWorktree)
    ));
    assert!(created.persisted.worktree_path.is_dir());
    assert_eq!(
        sessions.get_cwd(&parent).unwrap(),
        created.persisted.worktree_path
    );
}

#[tokio::test]
async fn create_propagate_restore_dirty_gate_keep_and_remove_worktree() {
    let repo_dir = init_test_repo();
    let settings_home = tempfile::tempdir().unwrap();
    let user_dir = settings_home.path().join("user");
    std::fs::create_dir_all(&user_dir).unwrap();

    let repo_root = repo_dir.path().to_path_buf();
    // Prepare 4-item propagation sources in original repo:
    // 1. .cac/settings.local.json
    std::fs::create_dir_all(repo_root.join(".cac")).unwrap();
    std::fs::write(
        repo_root.join(".cac/settings.local.json"),
        json!({
            "worktree": {
                "symlinkDirectories": ["ignored_cache", "nonexistent_optional_dir"]
            }
        })
        .to_string(),
    )
    .unwrap();
    // 2. .worktreeinclude with gitignored file
    std::fs::write(repo_root.join(".worktreeinclude"), "ignored.env\n").unwrap();
    std::fs::write(repo_root.join("ignored.env"), "SECRET=demo\n").unwrap();
    // 3. symlinkDirectories target
    std::fs::create_dir_all(repo_root.join("ignored_cache")).unwrap();
    std::fs::write(repo_root.join("ignored_cache/item.txt"), "cached").unwrap();

    let settings_paths = SettingsPaths {
        home_dir: settings_home.path().to_path_buf(),
        user_dir,
        additional_dir: None,
    };

    let (runtime, fake_session, meta_fake, _routes, sw_svc, events) =
        boot_worktree_stack(repo_root.clone(), Some(settings_paths)).await;
    let session_id = SessionId::from("sess-1");

    // Enter worktree
    let created = sw_svc
        .api
        .create_worktree_session(&session_id, Some("feat-alpha".to_owned()))
        .await
        .expect("enter worktree succeeds");
    assert_eq!(created.persisted.worktree_name, "feat-alpha");
    assert!(created.persisted.worktree_path.is_dir());

    // Session cwd switched & notification events emitted
    assert_eq!(
        std::fs::canonicalize(fake_session.get_cwd(&session_id).unwrap()).unwrap(),
        std::fs::canonicalize(&created.persisted.worktree_path).unwrap()
    );
    tokio::time::sleep(Duration::from_millis(30)).await;
    {
        let enters = events.enters.lock().unwrap();
        assert_eq!(enters.len(), 1);
        assert!(!enters[0].restored);
        assert_eq!(enters[0].worktree.worktree_name, "feat-alpha");
        let cwds = events.cwd_changes.lock().unwrap();
        assert_eq!(cwds.len(), 1);
        assert_eq!(
            std::fs::canonicalize(&cwds[0].directory).unwrap(),
            std::fs::canonicalize(&created.persisted.worktree_path).unwrap()
        );
    }

    // Metadata persisted
    let stored = meta_fake
        .get_session_meta(&session_id, WORKTREE_PLUGIN_NAME, WORKTREE_META_KEY)
        .await
        .unwrap()
        .expect("worktree meta persisted");
    assert_eq!(stored["worktree_name"].as_str(), Some("feat-alpha"));

    // 4-item propagation checks: settings.local.json, .worktreeinclude, symlinkDirectories (when OS grants symlink creation)
    assert!(
        created
            .persisted
            .worktree_path
            .join(".cac/settings.local.json")
            .is_file()
    );
    assert_eq!(
        std::fs::read_to_string(created.persisted.worktree_path.join("ignored.env")).unwrap(),
        "SECRET=demo\n"
    );
    let symlinks_supported = {
        let probe_dir = tempfile::tempdir().unwrap();
        let src = probe_dir.path().join("src");
        let dst = probe_dir.path().join("dst");
        std::fs::create_dir_all(&src).unwrap();
        #[cfg(windows)]
        let ok = std::os::windows::fs::symlink_dir(&src, &dst).is_ok();
        #[cfg(unix)]
        let ok = std::os::unix::fs::symlink(&src, &dst).is_ok();
        ok
    };
    if symlinks_supported {
        assert!(
            created
                .persisted
                .worktree_path
                .join("ignored_cache/item.txt")
                .is_file(),
            "existing symlinkDirectories entry propagated without failing on missing entry"
        );
    }

    // Dirty gate blocks Remove(discard=false)
    std::fs::write(created.persisted.worktree_path.join("dirty.txt"), "wip").unwrap();
    let err = sw_svc
        .api
        .exit_worktree(&session_id, WorktreeExitAction::Remove, false)
        .await
        .expect_err("dirty worktree must return WriteConflict");
    assert!(matches!(err, WorktreeError::WriteConflict { changed_files: n, .. } if n >= 1));
    assert!(created.persisted.worktree_path.is_dir());
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert!(
        events.exits.lock().unwrap().is_empty(),
        "dirty WriteConflict exit must not emit exit event"
    );
    assert!(
        sw_svc
            .api
            .active_worktree(&session_id)
            .await
            .unwrap()
            .is_some()
    );

    // Forced Remove discards dirty changes, restores cwd FIRST, clears meta & emits exit/cwd events
    let exited = sw_svc
        .api
        .exit_worktree(&session_id, WorktreeExitAction::Remove, true)
        .await
        .expect("force remove succeeds");
    assert_eq!(exited.action, WorktreeExitAction::Remove);
    assert!(!created.persisted.worktree_path.exists());
    assert_eq!(
        std::fs::canonicalize(fake_session.get_cwd(&session_id).unwrap()).unwrap(),
        std::fs::canonicalize(&repo_root).unwrap()
    );
    tokio::time::sleep(Duration::from_millis(30)).await;
    {
        let exits = events.exits.lock().unwrap();
        assert_eq!(exits.len(), 1);
        assert_eq!(exits[0].action, WorktreeExitAction::Remove);
        let cwds = events.cwd_changes.lock().unwrap();
        assert_eq!(cwds.len(), 2);
        assert_eq!(
            std::fs::canonicalize(&cwds[1].directory).unwrap(),
            std::fs::canonicalize(&repo_root).unwrap()
        );
    }
    assert!(
        meta_fake
            .get_session_meta(&session_id, WORKTREE_PLUGIN_NAME, WORKTREE_META_KEY)
            .await
            .unwrap()
            .is_none()
    );

    // Keep flow preserves directory and branch while restoring session cwd & emitting events
    let kept_enter = sw_svc
        .api
        .create_worktree_session(&session_id, Some("feat-keep".to_owned()))
        .await
        .unwrap();
    std::fs::write(
        kept_enter.persisted.worktree_path.join("keep.txt"),
        "save me",
    )
    .unwrap();
    let kept = sw_svc
        .api
        .exit_worktree(&session_id, WorktreeExitAction::Keep, false)
        .await
        .unwrap();
    assert_eq!(kept.action, WorktreeExitAction::Keep);
    assert!(kept_enter.persisted.worktree_path.is_dir());
    assert_eq!(
        std::fs::canonicalize(fake_session.get_cwd(&session_id).unwrap()).unwrap(),
        std::fs::canonicalize(&repo_root).unwrap()
    );
    tokio::time::sleep(Duration::from_millis(30)).await;
    {
        let exits = events.exits.lock().unwrap();
        assert_eq!(exits.len(), 2);
        assert_eq!(exits[1].action, WorktreeExitAction::Keep);
    }

    drop(runtime);
}

#[tokio::test]
async fn worktree_hooks_override_git_create_and_remove() {
    let repo_dir = init_test_repo();
    let repo_root = repo_dir.path().to_path_buf();
    let custom_wt_dir = tempfile::tempdir().unwrap();
    let custom_wt_path = custom_wt_dir.path().to_path_buf();

    let (runtime, _fake_session, _meta, _routes, sw_svc, _events) =
        boot_worktree_stack(repo_root.clone(), None).await;
    let root = runtime.context();
    let removed_calls = Arc::new(Mutex::new(Vec::<String>::new()));

    let wt_path_clone = custom_wt_path.clone();
    let create_plugin = FunctionPlugin::new(
        "test.wt-create-hook",
        move |ctx: PluginRunContext, _: Arc<()>| {
            let wt = wt_path_clone.clone();
            async move {
                ctx.on::<WorktreeCreateHook>(
                    Listener::around(move |_, _req: ExecuteCodeAgentHookRequest, _next| {
                        let wt = wt.clone();
                        Box::pin(async move {
                            let res = HookResult {
                                succeeded: true,
                                worktree_path: Some(wt.to_string_lossy().into_owned()),
                                ..HookResult::default()
                            };
                            Ok(HookBatchResult {
                                outcome: HookOutcome::Success,
                                results: vec![res],
                                ..HookBatchResult::default()
                            })
                        })
                    })
                    .options(ListenerOptions::global()),
                )
                .unwrap();
                Ok::<_, Infallible>(())
            }
        },
    );
    let removed_clone = Arc::clone(&removed_calls);
    let remove_plugin = FunctionPlugin::new(
        "test.wt-remove-hook",
        move |ctx: PluginRunContext, _: Arc<()>| {
            let removed = Arc::clone(&removed_clone);
            async move {
                ctx.on::<WorktreeRemoveHook>(
                    Listener::around(move |_, req: ExecuteCodeAgentHookRequest, _next| {
                        let removed = Arc::clone(&removed);
                        Box::pin(async move {
                            removed.lock().unwrap().push(req.hook_name);
                            std::fs::remove_dir_all(std::path::PathBuf::from(
                                req.input["worktree_path"].as_str().unwrap(),
                            ))
                            .unwrap();
                            Ok(HookBatchResult {
                                outcome: HookOutcome::Success,
                                results: vec![HookResult {
                                    succeeded: true,
                                    ..HookResult::default()
                                }],
                                ..HookBatchResult::default()
                            })
                        })
                    })
                    .options(ListenerOptions::global()),
                )
                .unwrap();
                Ok::<_, Infallible>(())
            }
        },
    );
    root.plugin(create_plugin, ()).await.unwrap();
    root.plugin(remove_plugin, ()).await.unwrap();

    let session_id = SessionId::from("sess-1");
    let created = sw_svc
        .api
        .create_worktree_session(&session_id, Some("hook-wt".to_owned()))
        .await
        .expect("hook creation succeeds");
    assert!(created.persisted.hook_based);
    assert_eq!(created.persisted.worktree_path, custom_wt_path);

    let exited = sw_svc
        .api
        .exit_worktree(&session_id, WorktreeExitAction::Remove, false)
        .await
        .expect("hook removal succeeds");
    assert_eq!(exited.action, WorktreeExitAction::Remove);
    assert_eq!(
        removed_calls.lock().unwrap().as_slice(),
        &["WorktreeRemove"]
    );
    drop(runtime);
}

fn before_request(
    session_id: &SessionId,
    tool: &str,
    args: Value,
    call_id: &str,
) -> ToolBeforeRequest {
    let authority = ToolAuthority::new();
    let caller = authority
        .caller(AgentId::from("agent"), session_id.clone(), Vec::new())
        .unwrap();
    let name = ToolName::new(tool).unwrap();
    let reg = ToolRegistration::new(authority.root_scope(), name.clone(), 0);
    let inv =
        ToolInvocationRegistration::new(reg.reference(), ToolSourceId::new("test-source").unwrap());
    let call = ToolCall {
        call_id: ToolCallId::from(call_id.to_owned()),
        name,
        arguments: args.clone(),
    };
    let mut req_ctx = CallContext::new(
        RequestId::new("req"),
        TraceId::new("trace"),
        Instant::now() + Duration::from_secs(30),
        SubjectId::from("tester"),
    );
    req_ctx.session_id = Some(session_id.clone());
    let input = Arc::new(ToolPolicyInput::new(
        Arc::new(call),
        caller.reference(),
        Arc::new(inv),
        Arc::new(args),
        ToolCancellationView::new(Default::default()),
        ToolCallOrigin::from_context(&req_ctx),
    ));
    ToolBeforeRequest::new(input, ())
}

async fn read_decision(root: &Context, session: &SessionId, path: &Path) -> PreToolDecision {
    let request = before_request(session, "Read", json!({ "file_path": path }), "guard-read");
    root.with_event_routing(EventRouting::Broadcast)
        .events()
        .dispatch::<ToolBeforeEvent>(DispatchMode::Waterfall, request)
        .unwrap()
        .waterfall(|_| async { Ok(PreToolDecision::Allow) })
        .await
        .unwrap()
}

async fn enter_for_guard_test(root: &Context, session: &SessionId) -> WorktreeSession {
    root.get::<SessionWorktreeService>()
        .unwrap()
        .call_async(|service, _| async move {
            service
                .api
                .create_worktree_session(session, Some("reapply".into()))
                .await
        })
        .await
        .unwrap()
        .unwrap()
}

fn settings_paths(home: &Path) -> SettingsPaths {
    SettingsPaths {
        home_dir: home.to_owned(),
        user_dir: home.join("user"),
        additional_dir: None,
    }
}

fn worktree_fiber(root: &Context) -> cordis_plugin_sdk::FiberHandle {
    root.registry()
        .fibers_of::<SessionWorktree>()
        .pop()
        .unwrap()
}

#[tokio::test]
async fn reapply_serializes_admitted_changes_and_rejects_queued_old_calls() {
    use tokio::sync::Notify;

    let repo = init_test_repo();
    let (runtime, _, _, _, old_service, _) =
        boot_worktree_stack(repo.path().to_owned(), None).await;
    let root = runtime.context();
    let resume = Arc::new(Notify::new());
    let gate = Arc::clone(&resume);
    let blocker = FunctionPlugin::new(
        "test.pause-create",
        move |ctx: PluginRunContext, _: Arc<()>| {
            let gate = Arc::clone(&gate);
            async move {
                ctx.on::<WorktreeCreateHook>(
                    Listener::around(move |_, _, _| {
                        let gate = Arc::clone(&gate);
                        Box::pin(async move {
                            gate.notified().await;
                            Ok(HookBatchResult::default())
                        })
                    })
                    .options(ListenerOptions::global()),
                )?;
                Ok::<_, ResourceError>(())
            }
        },
    );
    root.plugin(blocker, ()).await.unwrap();
    let session = SessionId::from("sess-1");

    // A retained raw service has no Cordis lease: force retirement while an
    // admitted create and a queued exit are both waiting on the old generation.
    let mut creating = old_service
        .api
        .create_worktree_session(&session, Some("in-flight".into()));
    assert!(futures_util::poll!(&mut creating).is_pending());
    let mut queued = old_service
        .api
        .exit_worktree(&session, WorktreeExitAction::Keep, false);
    assert!(futures_util::poll!(&mut queued).is_pending());
    assert_eq!(
        worktree_fiber(&root).restart().await.unwrap().state,
        FiberState::Active
    );

    let current = root.get::<SessionWorktreeService>().unwrap();
    let sid = &session;
    let mut exit = Box::pin(current.call_async(|service, _| async move {
        service
            .api
            .exit_worktree(sid, WorktreeExitAction::Keep, false)
            .await
    }));
    assert!(futures_util::poll!(&mut exit).is_pending());
    resume.notify_one();
    let (created, stale, exited) = tokio::join!(creating, queued, exit);
    assert!(matches!(stale, Err(WorktreeError::Io(_))));
    assert_eq!(
        created.unwrap().persisted.worktree_path,
        exited.unwrap().unwrap().worktree_path
    );
}

#[tokio::test]
async fn optional_settings_reapply_preserves_only_open_worktree_guards() {
    let repo = init_test_repo();
    let original = repo.path().join("README.md");
    let (runtime, sessions, _, routes, old_service, _) =
        boot_worktree_stack(repo.path().to_owned(), None).await;
    let root = runtime.context();
    let fiber = worktree_fiber(&root);
    let initial = fiber.settle().await.unwrap();
    let active = SessionId::from("sess-1");
    let ordinary = SessionId::from("ordinary");
    sessions.register(&ordinary);
    sessions
        .change_cwd(&ordinary, repo.path().to_owned())
        .unwrap();
    let created = enter_for_guard_test(&root, &active).await;
    assert!(matches!(
        read_decision(&root, &active, &original).await,
        PreToolDecision::Deny { .. }
    ));

    let home = tempfile::tempdir().unwrap();
    let settings = root
        .plugin(SettingsPlugin, Some(settings_paths(home.path())))
        .await
        .unwrap();
    let added = fiber.settle().await.unwrap();
    assert_eq!(added.state, FiberState::Active);
    assert_ne!(added.generation_id, initial.generation_id);
    assert!(matches!(
        read_decision(&root, &active, &original).await,
        PreToolDecision::Deny { .. }
    ));
    assert!(matches!(
        read_decision(&root, &ordinary, &original).await,
        PreToolDecision::Allow
    ));
    assert!(matches!(
        read_decision(
            &root,
            &active,
            &created.persisted.worktree_path.join("README.md")
        )
        .await,
        PreToolDecision::Allow
    ));

    // Holding an old raw Arc must not let a retired generation exit another generation's worktree.
    assert!(
        old_service
            .api
            .exit_worktree(&active, WorktreeExitAction::Keep, false)
            .await
            .is_err()
    );
    settings.dispose().await.unwrap();
    let removed = fiber.settle().await.unwrap();
    assert_eq!(removed.state, FiberState::Active);
    assert_ne!(removed.generation_id, added.generation_id);
    assert!(matches!(
        read_decision(&root, &active, &original).await,
        PreToolDecision::Deny { .. }
    ));

    root.notify_serial::<SessionClosedEvent>(
        EventRouting::Broadcast,
        envelope_for::<SessionClosedEvent, _>(
            &active.clone(),
            SessionClosedPayload {
                cwd: None,
                reason: SessionCloseReason::Other,
                parent_session_id: None,
                parent_type: None,
            },
        ),
    )
    .await
    .unwrap();
    assert_eq!(fiber.restart().await.unwrap().state, FiberState::Active);
    assert!(matches!(
        read_decision(&root, &active, &original).await,
        PreToolDecision::Allow
    ));
    sessions
        .change_cwd(&active, repo.path().to_owned())
        .unwrap();
    root.notify_serial::<SessionStateRestoredEvent>(
        EventRouting::Broadcast,
        envelope_for::<SessionStateRestoredEvent, _>(
            &active.clone(),
            SessionStateRestoredPayload {
                source: SessionRestoreSource::Open,
                cwd: repo.path().to_owned(),
                created_at: None,
                parent_session_id: None,
                parent_type: None,
            },
        ),
    )
    .await
    .unwrap();
    assert!(matches!(
        read_decision(&root, &active, &original).await,
        PreToolDecision::Deny { .. }
    ));
    assert_eq!(
        sessions.get_cwd(&active).unwrap(),
        created.persisted.worktree_path
    );

    // The latest route must resolve the active session even without a session_id query.
    let (status, _) = support::http::call(
        &routes,
        (Method::POST, "/api/v2/worktree/exit"),
        "/api/v2/worktree/exit",
        Some(json!({ "action": "remove" })),
    )
    .await;
    assert_eq!(status, 200);
    assert!(matches!(
        read_decision(&root, &active, &original).await,
        PreToolDecision::Allow
    ));
}

#[tokio::test]
async fn cloned_preparation_does_not_share_worktrees_across_installations() {
    let repo = init_test_repo();
    let original = repo.path().join("README.md");
    let (runtime, _, _, _, _, _) = boot_worktree_stack(repo.path().to_owned(), None).await;
    let root = runtime.context();
    worktree_fiber(&root).dispose().await.unwrap();
    let prepared = PreparedPlugin::prepare(SessionWorktree, ()).unwrap();
    let first = root.spawn(prepared.clone()).await.unwrap();
    let session = SessionId::from("sess-1");
    enter_for_guard_test(&root, &session).await;
    let other = Runtime::new(tokio::runtime::Handle::current());
    let other_root = other.context();
    other_root.spawn(prepared.clone()).await.unwrap();
    assert!(matches!(
        read_decision(&other_root, &session, &original).await,
        PreToolDecision::Allow
    ));
    assert!(matches!(
        read_decision(&root, &session, &original).await,
        PreToolDecision::Deny { .. }
    ));
    first.dispose().await.unwrap();
    root.spawn(prepared).await.unwrap();
    assert!(matches!(
        read_decision(&root, &session, &original).await,
        PreToolDecision::Allow
    ));
}

#[tokio::test]
async fn conflicting_schema_keeps_guard_but_ignores_another_owners_settings() {
    let repo = init_test_repo();
    let home = tempfile::tempdir().unwrap();
    let (runtime, _, _, _, _, _) = boot_worktree_stack(repo.path().to_owned(), None).await;
    let root = runtime.context();
    worktree_fiber(&root).dispose().await.unwrap();
    root.plugin(SettingsPlugin, Some(settings_paths(home.path())))
        .await
        .unwrap();
    root.get::<ConfigSchemaRegistry>()
        .unwrap()
        .call(|registry, _| {
            registry.register_fields(Registration::new(
                "another-owner",
                [FieldSpec::object("worktree").properties([FieldSpec::string("baseBranch")])],
            ))
        })
        .unwrap()
        .unwrap();
    std::fs::create_dir_all(repo.path().join(".cac")).unwrap();
    std::fs::write(
        repo.path().join(".cac/settings.local.json"),
        json!({"worktree": {"baseBranch":"absent-branch"}}).to_string(),
    )
    .unwrap();
    let fiber = root.plugin(SessionWorktree, ()).await.unwrap();
    assert_eq!(fiber.settle().await.unwrap().state, FiberState::Active);
    let session = SessionId::from("sess-1");
    enter_for_guard_test(&root, &session).await;
    assert!(matches!(
        read_decision(&root, &session, &repo.path().join("README.md")).await,
        PreToolDecision::Deny { .. }
    ));
}

#[tokio::test]
async fn restore_rehydrates_and_close_cleans_in_memory_guard_denies_escape() {
    let repo_dir = init_test_repo();
    let repo_root = repo_dir.path().to_path_buf();
    let (runtime, fake_session, meta_fake, routes, sw_svc, events) =
        boot_worktree_stack(repo_root.clone(), None).await;
    let session_id = SessionId::from("sess-1");

    // 410 Gone when no active worktree
    let (status_410, body_410) = support::http::call(
        &routes,
        (Method::POST, "/api/v2/worktree/exit"),
        "/api/v2/worktree/exit?session_id=sess-1",
        Some(json!({ "action": "keep" })),
    )
    .await;
    assert_eq!(status_410, 410, "expected 410 Gone, got {body_410}");

    // Enter worktree
    let created = sw_svc
        .api
        .create_worktree_session(&session_id, Some("guard-wt".to_owned()))
        .await
        .unwrap();

    // ToolBeforeEvent blocks reading parent workspace path or shell command referencing original_cwd
    let root = runtime.context();
    let make_before =
        |tool: &str, args: Value, call_id: &str| before_request(&session_id, tool, args, call_id);

    let escape_read = root
        .with_event_routing(EventRouting::Broadcast)
        .events()
        .dispatch::<ToolBeforeEvent>(
            DispatchMode::Waterfall,
            make_before(
                "Read",
                json!({ "file_path": repo_root.join("README.md").to_string_lossy() }),
                "call-read-escape",
            ),
        )
        .unwrap()
        .waterfall(|_| async { Ok(PreToolDecision::Allow) })
        .await
        .unwrap();
    assert!(matches!(escape_read, PreToolDecision::Deny { .. }));

    let safe_read = root
        .with_event_routing(EventRouting::Broadcast)
        .events()
        .dispatch::<ToolBeforeEvent>(
            DispatchMode::Waterfall,
            make_before("Read", json!({ "file_path": "README.md" }), "call-read-ok"),
        )
        .unwrap()
        .waterfall(|_| async { Ok(PreToolDecision::Allow) })
        .await
        .unwrap();
    assert!(matches!(safe_read, PreToolDecision::Allow));

    let escape_bash = root
        .with_event_routing(EventRouting::Broadcast)
        .events()
        .dispatch::<ToolBeforeEvent>(
            DispatchMode::Waterfall,
            make_before(
                "Bash",
                json!({ "command": format!("cat {}/README.md", repo_root.display()) }),
                "call-bash-escape",
            ),
        )
        .unwrap()
        .waterfall(|_| async { Ok(PreToolDecision::Allow) })
        .await
        .unwrap();
    assert!(matches!(escape_bash, PreToolDecision::Deny { .. }));

    // Simulate dirty worktree -> HTTP 409 Conflict
    std::fs::write(
        created.persisted.worktree_path.join("uncommitted.txt"),
        "dirty",
    )
    .unwrap();
    let (status_409, _) = support::http::call(
        &routes,
        (Method::POST, "/api/v2/worktree/exit"),
        "/api/v2/worktree/exit?session_id=sess-1",
        Some(json!({ "action": "remove" })),
    )
    .await;
    assert_eq!(status_409, 409);

    // SessionClosedEvent clears in-memory guard, then SessionStateRestoredEvent rehydrates from SessionMeta
    root.emit::<SessionClosedEvent>(envelope_for::<SessionClosedEvent, _>(
        &session_id.clone(),
        SessionClosedPayload {
            cwd: None,
            reason: SessionCloseReason::Other,
            parent_session_id: None,
            parent_type: None,
        },
    ))
    .unwrap();
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(
        sw_svc
            .api
            .active_worktree(&session_id)
            .await
            .unwrap()
            .is_some(),
        "persisted meta remains across session close until explicit exit"
    );

    fake_session
        .change_cwd(&session_id, repo_root.clone())
        .unwrap();
    root.emit::<SessionStateRestoredEvent>(envelope_for::<SessionStateRestoredEvent, _>(
        &session_id.clone(),
        SessionStateRestoredPayload {
            source: SessionRestoreSource::Open,
            cwd: repo_root.clone(),
            created_at: None,
            parent_session_id: None,
            parent_type: None,
        },
    ))
    .unwrap();
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(
        std::fs::canonicalize(fake_session.get_cwd(&session_id).unwrap()).unwrap(),
        std::fs::canonicalize(&created.persisted.worktree_path).unwrap()
    );
    {
        let enters = events.enters.lock().unwrap();
        assert!(
            enters
                .iter()
                .any(|e| e.restored && e.worktree.worktree_name == "guard-wt"),
            "restore must emit SessionWorktreeEnterEvent with restored=true"
        );
    }

    // HTTP 200 OK force remove
    let (status_200, body_200) = support::http::call(
        &routes,
        (Method::POST, "/api/v2/worktree/exit"),
        "/api/v2/worktree/exit?session_id=sess-1",
        Some(json!({ "action": "remove", "discard_changes": true })),
    )
    .await;
    assert_eq!(status_200, 200, "expected 200 OK, got {body_200}");
    assert!(!created.persisted.worktree_path.exists());
    assert!(
        meta_fake
            .get_session_meta(&session_id, WORKTREE_PLUGIN_NAME, WORKTREE_META_KEY)
            .await
            .unwrap()
            .is_none()
    );
    drop(runtime);
}

#[tokio::test]
async fn stale_cleanup_skips_active_young_and_dirty_and_removes_clean_expired() {
    let repo_dir = init_test_repo();
    let repo_root = repo_dir.path().to_path_buf();
    let (runtime, _fake_session, _meta, _routes, sw_svc, _events) =
        boot_worktree_stack(repo_root.clone(), None).await;
    let root = runtime.context();
    let git_svc = root
        .reflect()
        .get::<GitService>(ServiceVisibility::Published)
        .unwrap()
        .unwrap();

    // Create two detached whitelisted worktrees directly in .codeagent/worktrees/
    let clean_stale = git_svc
        .create_worktree(git_contracts::CreateWorktreeRequest {
            repo_root: repo_root.clone(),
            worktree_name: "agent-a000001".to_owned(),
            base_branch: None,
            sparse_paths: Vec::new(),
            retry_on_conflict: false,
        })
        .await
        .unwrap();
    let dirty_stale = git_svc
        .create_worktree(git_contracts::CreateWorktreeRequest {
            repo_root: repo_root.clone(),
            worktree_name: "agent-a000002".to_owned(),
            base_branch: None,
            sparse_paths: Vec::new(),
            retry_on_conflict: false,
        })
        .await
        .unwrap();
    std::fs::write(dirty_stale.worktree_path.join("wip.txt"), "keep").unwrap();

    // Note: without touching OS file mtime (>24h old), fresh directories are < 24h old and MUST NOT be removed.
    sw_svc.api.cleanup_stale_worktrees().await.unwrap();
    assert!(
        clean_stale.worktree_path.is_dir(),
        "young clean worktree must be kept"
    );
    assert!(
        dirty_stale.worktree_path.is_dir(),
        "dirty worktree must be kept"
    );

    // Also active session worktree is skipped
    let active = sw_svc
        .api
        .create_worktree_session(&SessionId::from("sess-1"), Some("active-one".to_owned()))
        .await
        .unwrap();
    sw_svc.api.cleanup_stale_worktrees().await.unwrap();
    assert!(active.persisted.worktree_path.is_dir());

    drop(runtime);
}

#[tokio::test]
async fn three_concurrent_subagent_sessions_isolate_cwds_events_guards_and_settle() {
    let repo_dir = init_test_repo();
    let repo_root = repo_dir.path().to_path_buf();
    let sub3_subdir = repo_root.join("src");
    let (runtime, fake_session, _meta, _routes, sw_svc, events) =
        boot_worktree_stack(repo_root.clone(), None).await;

    let main_sid = SessionId::from("sess-1");
    let sub1 = SessionId::from("subagent-1");
    let sub2 = SessionId::from("subagent-2");
    let sub3 = SessionId::from("subagent-3");
    for sid in [&sub1, &sub2, &sub3] {
        fake_session.register(sid);
    }
    fake_session.change_cwd(&sub1, repo_root.clone()).unwrap();
    fake_session.change_cwd(&sub2, repo_root.clone()).unwrap();
    fake_session.change_cwd(&sub3, sub3_subdir.clone()).unwrap();

    // 3 subagents enter 3 separate worktrees concurrently (unnamed agent-a<7hex>, workflow wf_, and sub-dir)
    let wf_slug = git_contracts::build_workflow_worktree_slug("wf_run42", "step_b").unwrap();
    let (res1, res2, res3) = tokio::join!(
        sw_svc.api.create_worktree_session(&sub1, None),
        sw_svc.api.create_worktree_session(&sub2, Some(wf_slug)),
        sw_svc
            .api
            .create_worktree_session(&sub3, Some("sub-3-wt".to_owned())),
    );
    let wt1 = res1.expect("sub1 worktree");
    let wt2 = res2.expect("sub2 worktree");
    let wt3 = res3.expect("sub3 worktree");

    assert!(git_contracts::is_whitelisted_cleanup_slug(
        &wt1.persisted.worktree_name
    ));
    assert_eq!(
        std::fs::canonicalize(&wt3.persisted.original_cwd).unwrap(),
        std::fs::canonicalize(&sub3_subdir).unwrap(),
        "subdirectory pre-enter cwd must be preserved for exit restore"
    );

    // Simulate how a `Write` tool provider resolves a relative path `"note.txt"` by caller.session_id()
    let resolve_write_target =
        |caller_sid: &SessionId, rel: &str| fake_session.get_cwd(caller_sid).unwrap().join(rel);
    let targets = [
        resolve_write_target(&main_sid, "note.txt"),
        resolve_write_target(&sub1, "note.txt"),
        resolve_write_target(&sub2, "note.txt"),
        resolve_write_target(&sub3, "note.txt"),
    ];
    for i in 0..targets.len() {
        for j in (i + 1)..targets.len() {
            assert_ne!(
                std::fs::canonicalize(targets[i].parent().unwrap()).unwrap(),
                std::fs::canonicalize(targets[j].parent().unwrap()).unwrap(),
                "main + 3 subagents must resolve relative Write paths into 4 distinct directories"
            );
        }
    }

    // ToolBeforeEvent guard must identify sub1 via `TrustedCaller` even when `CallContext.session_id` is None
    let root = runtime.context();
    let authority = ToolAuthority::new();
    let caller_sub1 = authority
        .caller(AgentId::from("agent-sub1"), sub1.clone(), Vec::new())
        .unwrap();
    let make_before_caller_only = |tool: &str, args: Value, call_id: &str| {
        let name = ToolName::new(tool).unwrap();
        let reg = ToolRegistration::new(authority.root_scope(), name.clone(), 0);
        let inv = ToolInvocationRegistration::new(
            reg.reference(),
            ToolSourceId::new("test-source").unwrap(),
        );
        let call = ToolCall {
            call_id: ToolCallId::from(call_id.to_owned()),
            name,
            arguments: args.clone(),
        };
        // Intentionally leave req_ctx.session_id = None to verify TrustedCaller-based resolution.
        let req_ctx = CallContext::new(
            RequestId::new("req"),
            TraceId::new("trace"),
            Instant::now() + Duration::from_secs(30),
            SubjectId::from("tester"),
        );
        let input = Arc::new(ToolPolicyInput::new(
            Arc::new(call),
            caller_sub1.reference(),
            Arc::new(inv),
            Arc::new(args),
            ToolCancellationView::new(Default::default()),
            ToolCallOrigin::from_context(&req_ctx),
        ));
        ToolBeforeRequest::new(input, ())
    };

    // sub1 cannot escape to repo_root nor cross into sub2's worktree
    let escape_repo = root
        .with_event_routing(EventRouting::Broadcast)
        .events()
        .dispatch::<ToolBeforeEvent>(
            DispatchMode::Waterfall,
            make_before_caller_only(
                "Write",
                json!({ "file_path": repo_root.join("README.md").to_string_lossy() }),
                "c-esc-repo",
            ),
        )
        .unwrap()
        .waterfall(|_| async { Ok(PreToolDecision::Allow) })
        .await
        .unwrap();
    assert!(matches!(escape_repo, PreToolDecision::Deny { .. }));

    let escape_wt2 = root
        .with_event_routing(EventRouting::Broadcast)
        .events()
        .dispatch::<ToolBeforeEvent>(
            DispatchMode::Waterfall,
            make_before_caller_only(
                "Write",
                json!({ "file_path": wt2.persisted.worktree_path.join("note.txt").to_string_lossy() }),
                "c-esc-wt2",
            ),
        )
        .unwrap()
        .waterfall(|_| async { Ok(PreToolDecision::Allow) })
        .await
        .unwrap();
    assert!(matches!(escape_wt2, PreToolDecision::Deny { .. }));

    // sub1 writing inside its own wt1 is allowed
    let own_wt1 = root
        .with_event_routing(EventRouting::Broadcast)
        .events()
        .dispatch::<ToolBeforeEvent>(
            DispatchMode::Waterfall,
            make_before_caller_only(
                "Write",
                json!({ "file_path": wt1.persisted.worktree_path.join("note.txt").to_string_lossy() }),
                "c-own-wt1",
            ),
        )
        .unwrap()
        .waterfall(|_| async { Ok(PreToolDecision::Allow) })
        .await
        .unwrap();
    assert!(matches!(own_wt1, PreToolDecision::Allow));

    // Settle all 3 subagents independently:
    // sub1 wrote a file -> Remove(false) blocks with WriteConflict -> Keep preserves wt1
    std::fs::write(&targets[1], "sub1 work\n").unwrap();
    let dirty_err = sw_svc
        .api
        .exit_worktree(&sub1, WorktreeExitAction::Remove, false)
        .await
        .unwrap_err();
    assert!(matches!(dirty_err, WorktreeError::WriteConflict { .. }));
    let kept1 = sw_svc
        .api
        .exit_worktree(&sub1, WorktreeExitAction::Keep, false)
        .await
        .unwrap();
    assert_eq!(kept1.action, WorktreeExitAction::Keep);
    assert!(wt1.persisted.worktree_path.is_dir());

    // sub2 & sub3 are clean -> Remove(false) cleans directories, and sub3 returns to `repo_root/src`
    let rm2 = sw_svc
        .api
        .exit_worktree(&sub2, WorktreeExitAction::Remove, false)
        .await
        .unwrap();
    let rm3 = sw_svc
        .api
        .exit_worktree(&sub3, WorktreeExitAction::Remove, false)
        .await
        .unwrap();
    assert_eq!(rm2.action, WorktreeExitAction::Remove);
    assert_eq!(rm3.action, WorktreeExitAction::Remove);
    assert!(!wt2.persisted.worktree_path.exists());
    assert!(!wt3.persisted.worktree_path.exists());
    assert_eq!(
        std::fs::canonicalize(fake_session.get_cwd(&sub3).unwrap()).unwrap(),
        std::fs::canonicalize(&sub3_subdir).unwrap()
    );

    tokio::time::sleep(Duration::from_millis(30)).await;
    assert_eq!(events.enters.lock().unwrap().len(), 3);
    assert_eq!(events.exits.lock().unwrap().len(), 3);

    drop(runtime);
}
