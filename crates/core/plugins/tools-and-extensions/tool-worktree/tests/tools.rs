//! End-to-end tool tests for `EnterWorktree` and `ExitWorktree` executed through `ToolRuntimeService`.

use codeagent_plugin_git::{GitPlugin, GitPluginConfig};
use codeagent_plugin_observability_service::{OperationRecordLimits, OperationRecordsHost};
use codeagent_plugin_session_management::codeagent::session_worktree::SessionWorktree;
use codeagent_plugin_tool_runtime::{
    ToolRuntimeHost, ToolRuntimeLimits, ToolRuntimeProviderPlugin,
};
use codeagent_plugin_tool_worktree::{WorktreeToolConfig, WorktreeToolPlugin, WorktreeToolService};
use context_management_contracts::BoxFuture;
use context_management_contracts::session::service::SessionService;
use context_management_contracts::session::{
    AppendMessageError, CloseReport, CreateSessionParams, CrossProjectResumeResult,
    DeleteMessageError, ExportResponse, InsertMessageError, ListSessionsParams, Message,
    MessageRevision, MessageView, ReplaceMessageError, ResetMessagesError, RewindMessageError,
    SessionApi, SessionCloseReason, SessionContext, SessionDirectory, SessionError, SessionHandle,
    SessionInfo, SessionLogEntry, SessionResponse, SessionTime,
};
use context_management_contracts::transcript::AppendReceipt;
use cordis_plugin_sdk::{
    InjectSpec, Plugin, PluginRunContext, PreparedPlugin, Runtime, Service, ServiceVisibility,
    sdk::PropertyContextExt,
};
use core_contracts::{
    AgentId, CallContext, CancellationToken, RequestId, SessionId, SubjectId, ToolCallId, TraceId,
};
use serde_json::{Value, json};
use std::collections::{BTreeSet, HashMap};
use std::convert::Infallible;
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tool_execution_contracts::{
    ToolAccessPolicy, ToolAuthority, ToolCall, ToolCallContext, ToolGateway, ToolName, ToolOutcome,
    ToolPreparation, ToolResult, ToolRuntimeService,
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
    std::fs::write(root.join("README.md"), "hello\n").unwrap();
    git(root, &["add", "."]);
    git(root, &["commit", "-m", "init"]);
    dir
}

#[derive(Clone, Default)]
struct TestSession {
    cwds: Arc<Mutex<HashMap<SessionId, PathBuf>>>,
}

impl SessionApi for TestSession {
    fn create_session(
        &self,
        params: CreateSessionParams,
    ) -> BoxFuture<'_, Result<SessionHandle, SessionError>> {
        let sid = params.session_id.unwrap_or_else(|| SessionId::from("s1"));
        let cwd = params.cwd.unwrap_or_else(|| PathBuf::from("."));
        self.cwds.lock().unwrap().insert(sid.clone(), cwd.clone());
        Box::pin(async move {
            Ok(SessionHandle {
                context: SessionContext {
                    session_id: sid,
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
            })
        })
    }

    fn open_session<'a>(
        &'a self,
        _id: &'a SessionId,
        _cwd: Option<PathBuf>,
        _parent_session_id: Option<&'a SessionId>,
    ) -> BoxFuture<'a, Result<SessionHandle, SessionError>> {
        Box::pin(async { Err(SessionError::NotFound) })
    }

    fn get_cwd(&self, session_id: &SessionId) -> Result<PathBuf, SessionError> {
        self.cwds
            .lock()
            .unwrap()
            .get(session_id)
            .cloned()
            .ok_or(SessionError::NotFound)
    }

    fn change_cwd(
        &self,
        session_id: &SessionId,
        target_dir: PathBuf,
    ) -> Result<PathBuf, SessionError> {
        let mut guard = self.cwds.lock().unwrap();
        let prev = guard
            .get(session_id)
            .cloned()
            .ok_or(SessionError::NotFound)?;
        guard.insert(session_id.clone(), target_dir);
        Ok(prev)
    }

    fn delete_session<'a>(&'a self, _id: &'a SessionId) -> BoxFuture<'a, Result<(), SessionError>> {
        Box::pin(async { Err(SessionError::NotFound) })
    }

    fn close_session<'a>(
        &'a self,
        _id: &'a SessionId,
        _reason: Option<SessionCloseReason>,
    ) -> BoxFuture<'a, Result<CloseReport, SessionError>> {
        Box::pin(async { Err(SessionError::NotFound) })
    }

    fn list_sessions(
        &self,
        _p: ListSessionsParams,
    ) -> BoxFuture<'_, Result<Vec<SessionResponse>, SessionError>> {
        Box::pin(async { Ok(Vec::new()) })
    }

    fn get_session<'a>(
        &'a self,
        id: &'a SessionId,
    ) -> BoxFuture<'a, Result<SessionResponse, SessionError>> {
        let dir = self
            .cwds
            .lock()
            .unwrap()
            .get(id)
            .cloned()
            .unwrap_or_else(|| PathBuf::from("."));
        let sid = id.clone();
        Box::pin(async move {
            Ok(SessionResponse {
                info: SessionInfo {
                    id: sid,
                    directory: dir,
                    project_id: "test".to_owned(),
                    version: None,
                    time: SessionTime::default(),
                    parent_id: None,
                    parent_type: None,
                },
                title: None,
                tag: None,
                metadata: Default::default(),
                file_size: None,
                message_count: Some(0),
            })
        })
    }

    fn export_session<'a>(
        &'a self,
        _id: &'a SessionId,
        _filename: Option<&'a str>,
    ) -> BoxFuture<'a, Result<ExportResponse, SessionError>> {
        Box::pin(async { Err(SessionError::NotFound) })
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
        _id: &SessionId,
        _new_cwd: &Path,
    ) -> Result<CrossProjectResumeResult, SessionError> {
        Ok(CrossProjectResumeResult::UnknownProject)
    }

    fn get_session_messages(
        &self,
        _id: &SessionId,
        _rev: Option<&MessageRevision>,
    ) -> Result<MessageView, SessionError> {
        Err(SessionError::NotFound)
    }

    fn append_message<'a>(
        &'a self,
        _id: &'a SessionId,
        _m: Message,
        _rev: Option<MessageRevision>,
    ) -> BoxFuture<'a, Result<AppendReceipt, AppendMessageError>> {
        Box::pin(async { unreachable!() })
    }

    fn replace_message<'a>(
        &'a self,
        _id: &'a SessionId,
        _r: context_management_contracts::session::MessageRange,
        _m: Vec<Message>,
        _rev: Option<MessageRevision>,
    ) -> BoxFuture<'a, Result<AppendReceipt, ReplaceMessageError>> {
        Box::pin(async { unreachable!() })
    }

    fn insert_message<'a>(
        &'a self,
        _id: &'a SessionId,
        _b: Option<context_management_contracts::session::MessageId>,
        _m: Vec<Message>,
        _rev: Option<MessageRevision>,
    ) -> BoxFuture<'a, Result<AppendReceipt, InsertMessageError>> {
        Box::pin(async { unreachable!() })
    }

    fn delete_message<'a>(
        &'a self,
        _id: &'a SessionId,
        _r: context_management_contracts::session::MessageRange,
        _rev: Option<MessageRevision>,
    ) -> BoxFuture<'a, Result<AppendReceipt, DeleteMessageError>> {
        Box::pin(async { unreachable!() })
    }

    fn rewind_message<'a>(
        &'a self,
        _id: &'a SessionId,
        _m: context_management_contracts::session::MessageId,
        _rev: Option<MessageRevision>,
    ) -> BoxFuture<'a, Result<AppendReceipt, RewindMessageError>> {
        Box::pin(async { unreachable!() })
    }

    fn reset_messages<'a>(
        &'a self,
        _id: &'a SessionId,
    ) -> BoxFuture<'a, Result<SessionInfo, ResetMessagesError>> {
        Box::pin(async { unreachable!() })
    }
}

struct TestSessionPlugin(TestSession);
impl Plugin for TestSessionPlugin {
    type Config = ();
    type Input = ();
    type PrepareError = Infallible;
    type ApplyError = Infallible;
    fn name(&self) -> &str {
        SessionService::NAME
    }
    fn prepare(&self, (): ()) -> Result<(), Infallible> {
        Ok(())
    }
    fn inject(&self, _: &()) -> InjectSpec {
        InjectSpec::none()
    }
    async fn apply(&self, ctx: PluginRunContext, _: &()) -> Result<(), Infallible> {
        ctx.provide(Arc::new(SessionService {
            api: Box::new(self.0.clone()),
        }))
        .unwrap();
        Ok(())
    }
}

fn recorder() -> observability_service_contracts::OperationRecorder {
    let n = |v| NonZeroUsize::new(v).unwrap();
    OperationRecordsHost::new(OperationRecordLimits {
        max_operations: n(256),
        max_active: n(128),
        max_marks: n(32),
        max_query: n(256),
        max_storage_bytes: n(4 * 1024 * 1024),
    })
    .unwrap()
    .recorder()
}

fn limits() -> ToolRuntimeLimits {
    let n = |v| NonZeroUsize::new(v).unwrap();
    ToolRuntimeLimits {
        max_json_depth: n(32),
        cancellation_poll: Duration::from_millis(2),
        progress_interval: Duration::from_millis(20),
        governance_timeout: Some(Duration::from_secs(2)),
    }
}

async fn execute_tool(
    tr: &Arc<ToolRuntimeService>,
    authority: &ToolAuthority,
    session_id: &SessionId,
    tool: &str,
    args: Value,
    call_id: &str,
) -> ToolResult {
    let caller = authority
        .caller(AgentId::from("agent"), session_id.clone(), Vec::new())
        .unwrap();
    let policy =
        ToolAccessPolicy::new(caller, authority.root_scope(), None, BTreeSet::new()).unwrap();
    let mut req = CallContext::new(
        RequestId::new("req"),
        TraceId::new("trace"),
        Instant::now() + Duration::from_secs(30),
        SubjectId::from("tester"),
    );
    req.session_id = Some(session_id.clone());
    let call_ctx = ToolCallContext::new(req, policy).unwrap();
    let call = ToolCall {
        call_id: ToolCallId::from(call_id.to_owned()),
        name: ToolName::new(tool).unwrap(),
        arguments: args,
    };
    let inv = match tr.prepare(call, call_ctx).await.expect("tool prepare") {
        ToolPreparation::Ready(prepared) => tr.invoke(prepared).await.expect("tool invoke"),
        ToolPreparation::Finished(result) => result,
    };
    match inv.outcome().as_ref().expect("tool outcome") {
        ToolOutcome::Completed(result) => result.clone(),
        other => panic!("unexpected tool outcome: {other:?}"),
    }
}

#[tokio::test]
async fn enter_and_exit_worktree_tools_work_end_to_end_via_runtime() {
    let repo = init_test_repo();
    let repo_root = repo.path().to_path_buf();
    let session_id = SessionId::from("tool-wt-sess");
    let test_session = TestSession::default();
    test_session
        .cwds
        .lock()
        .unwrap()
        .insert(session_id.clone(), repo_root.clone());

    let authority = Arc::new(ToolAuthority::new());
    let host = Arc::new(
        ToolRuntimeHost::new(
            Arc::clone(&authority),
            limits(),
            tokio::runtime::Handle::current(),
            recorder(),
        )
        .unwrap(),
    );
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let ctx = runtime.context();
    ctx.spawn(PreparedPlugin::prepare(ToolRuntimeProviderPlugin, host).unwrap())
        .await
        .unwrap();
    ctx.plugin(TestSessionPlugin(test_session.clone()), ())
        .await
        .unwrap();
    ctx.plugin(GitPlugin, GitPluginConfig::default())
        .await
        .unwrap();
    ctx.plugin(SessionWorktree, None).await.unwrap();
    ctx.plugin(
        WorktreeToolPlugin,
        WorktreeToolConfig {
            tool_scope: Some(authority.root_scope()),
        },
    )
    .await
    .unwrap();

    let tr = ctx
        .reflect()
        .get::<ToolRuntimeService>(ServiceVisibility::Published)
        .unwrap()
        .unwrap();
    let _wt_svc = ctx
        .reflect()
        .get::<WorktreeToolService>(ServiceVisibility::Published)
        .unwrap()
        .unwrap();

    // 1. EnterWorktree
    let enter_res = execute_tool(
        &tr,
        &authority,
        &session_id,
        "EnterWorktree",
        json!({ "name": "feature-tool" }),
        "call-1",
    )
    .await;
    assert!(
        !enter_res.is_error,
        "EnterWorktree error: {}",
        enter_res.content
    );
    let enter_json = enter_res.structured.expect("structured enter output");
    let wt_path = PathBuf::from(enter_json["worktree_path"].as_str().unwrap());
    assert!(wt_path.is_dir());
    assert_eq!(
        enter_json["head_commit"],
        git(&repo_root, &["rev-parse", "HEAD"])
    );
    assert_eq!(
        std::fs::canonicalize(test_session.get_cwd(&session_id).unwrap()).unwrap(),
        std::fs::canonicalize(&wt_path).unwrap()
    );

    // 2. Dirty file triggers structured WriteConflict guidance on ExitWorktree(remove)
    std::fs::write(wt_path.join("uncommitted.txt"), "dirty").unwrap();
    let dirty_exit = execute_tool(
        &tr,
        &authority,
        &session_id,
        "ExitWorktree",
        json!({ "action": "remove" }),
        "call-2",
    )
    .await;
    assert!(dirty_exit.is_error, "expected non-fatal conflict guidance");
    let conflict = dirty_exit.structured.unwrap();
    assert_eq!(conflict["code"], "write_conflict");
    assert!(wt_path.is_dir(), "worktree remains on conflict");

    // 3. ExitWorktree(remove, discard_changes=true) succeeds and restores original cwd
    let force_exit = execute_tool(
        &tr,
        &authority,
        &session_id,
        "ExitWorktree",
        json!({ "action": "remove", "discard_changes": true }),
        "call-3",
    )
    .await;
    assert!(
        !force_exit.is_error,
        "force exit failed: {}",
        force_exit.content
    );
    assert!(!wt_path.exists());
    assert_eq!(
        std::fs::canonicalize(test_session.get_cwd(&session_id).unwrap()).unwrap(),
        std::fs::canonicalize(&repo_root).unwrap()
    );

    drop(runtime);
}
