//! Full-stack E2E test for Worktree plugins in `core-bootstrap`:
//! `EnterWorktree` -> `Write`/`Read` scoped to worktree -> parent escape blocked ->
//! `POST /api/v2/worktree/exit` 409 dirty gate -> forced remove 200 & cwd restore.

use codeagent_plugin_configuration_and_feature_flags::ProfileExt as _;
use configuration_and_feature_flags_contracts::Profile;
use core_bootstrap::LocalService;
use core_contracts::{AgentId, CallContext, RequestId, SessionId, SubjectId, ToolCallId, TraceId};
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::io;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::oneshot;
use tokio::task::JoinHandle;
use tokio::time::timeout;
use tool_execution_contracts::{
    ToolAccessPolicy, ToolAuthority, ToolCall, ToolCallContext, ToolCatalog, ToolGateway, ToolName,
    ToolOutcome, ToolPreparation, ToolResult, ToolRuntimeService,
};

const AUTH: &str = "local-worktree-e2e-test";
const SESSION: &str = "2a1b2c3d-4e5f-4678-89ab-cdef01234567";
const DEADLINE: Duration = Duration::from_secs(15);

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

fn init_repo() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    git(root, &["init", "-b", "main"]);
    git(root, &["config", "user.email", "test@example.com"]);
    git(root, &["config", "user.name", "Test User"]);
    std::fs::write(root.join("README.md"), "hello from main\n").unwrap();
    git(root, &["add", "."]);
    git(root, &["commit", "-m", "init"]);
    dir
}

async fn request(
    address: SocketAddr,
    method: &str,
    path: &str,
    body: Option<Value>,
) -> (u16, Value) {
    timeout(DEADLINE, async {
        let mut socket = TcpStream::connect(address).await.unwrap();
        let body = body.map_or_else(String::new, |v| v.to_string());
        let message = format!(
            "{method} {path} HTTP/1.1\r\nHost: {address}\r\nAuthorization: Bearer {AUTH}\r\nContent-Type: application/json\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        );
        socket.write_all(message.as_bytes()).await.unwrap();
        let mut response = String::new();
        socket.read_to_string(&mut response).await.unwrap();
        let (headers, body) = response.split_once("\r\n\r\n").unwrap();
        let status = headers
            .split_whitespace()
            .nth(1)
            .unwrap()
            .parse()
            .unwrap();
        let body = serde_json::from_str(body).unwrap_or_else(|_| Value::String(body.to_owned()));
        (status, body)
    })
    .await
    .unwrap()
}

fn percent_encode(raw: &str) -> String {
    let mut out = String::new();
    for b in raw.as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(*b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

async fn run_tool(
    catalog: &Arc<ToolRuntimeService>,
    authority: &Arc<ToolAuthority>,
    name: &str,
    args: Value,
    call_id: &str,
) -> Result<ToolResult, String> {
    let session_id = SessionId::from(SESSION);
    let caller = authority
        .caller(AgentId::from("agent"), session_id.clone(), Vec::new())
        .unwrap();
    let policy = ToolAccessPolicy::new(
        caller,
        authority.root_scope(),
        None::<BTreeSet<ToolName>>,
        BTreeSet::new(),
    )
    .unwrap();
    let mut req = CallContext::new(
        RequestId::new("req"),
        TraceId::new("trace"),
        Instant::now() + Duration::from_secs(15),
        SubjectId::from("local-user"),
    );
    req.session_id = Some(session_id);
    let ctx = ToolCallContext::new(req, policy).unwrap();
    let call = ToolCall {
        call_id: ToolCallId::from(call_id.to_owned()),
        name: ToolName::new(name).unwrap(),
        arguments: args,
    };
    let inv = match catalog
        .prepare(call, ctx)
        .await
        .map_err(|e| format!("{e:?}"))?
    {
        ToolPreparation::Ready(prepared) => catalog
            .invoke(prepared)
            .await
            .map_err(|e| format!("{e:?}"))?,
        ToolPreparation::Finished(result) => result,
    };
    match inv.outcome().as_ref().map_err(|e| format!("{e:?}"))? {
        ToolOutcome::Completed(result) => Ok(result.clone()),
        other => Err(format!("non-completed outcome: {other:?}")),
    }
}

#[tokio::test]
async fn worktree_e2e_enter_isolate_escape_deny_and_http_exit() {
    let repo = init_repo();
    let repo_root = repo.path().canonicalize().unwrap();
    let data_dir = tempfile::tempdir().unwrap();
    let config_dir = data_dir.path().join("user_config");
    std::fs::create_dir_all(&config_dir).unwrap();
    std::fs::write(
        config_dir.join("settings.json"),
        r#"{"permissions":{"defaultMode":"bypassPermissions"}}"#,
    )
    .unwrap();
    // SAFETY: `worktree_e2e` runs in its own integration-test process with a single test.
    unsafe { std::env::set_var("CODEAGENT3_CONFIG_DIR", &config_dir) };

    let profile = Profile::from_yaml(
        "worktree e2e profile",
        &format!(
            "fs:\n  cwd: {}\n",
            serde_json::to_string(&repo_root).unwrap()
        ),
    )
    .unwrap();

    let service = LocalService::open_with_profile(
        &data_dir.path().canonicalize().unwrap(),
        "127.0.0.1:0".parse().unwrap(),
        AUTH,
        &profile,
    )
    .await
    .unwrap();

    let tr = service.tool_runtime().expect("tool runtime mounted");
    let catalog = Arc::clone(&tr.service);
    let authority = Arc::clone(&tr.authority);
    let address = service.local_addr().unwrap();
    let (stop, stopped) = oneshot::channel();
    let server: JoinHandle<io::Result<()>> = tokio::spawn(async move {
        service
            .serve_until(async move {
                let _ = stopped.await;
            })
            .await
    });

    // Wait for HTTP routes and registered tools to become active.
    timeout(DEADLINE, async {
        loop {
            let (status, _) = request(address, "GET", "/api/v1/session", None).await;
            if status == 200 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .unwrap();

    let access = ToolAccessPolicy::new(
        authority
            .caller(AgentId::from("agent"), SessionId::from(SESSION), Vec::new())
            .unwrap(),
        authority.root_scope(),
        None,
        BTreeSet::new(),
    )
    .unwrap();
    timeout(DEADLINE, async {
        for tool in ["EnterWorktree", "ExitWorktree", "Read", "Write"] {
            while catalog
                .lookup(&ToolName::new(tool).unwrap(), &access)
                .unwrap()
                .is_none()
            {
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        }
    })
    .await
    .unwrap();

    // Create session bound to the git repository root.
    let dir_q = percent_encode(&repo_root.to_string_lossy());
    let (status, body) = request(
        address,
        "POST",
        &format!("/api/v1/session?directory={dir_q}"),
        Some(json!({ "sessionId": SESSION })),
    )
    .await;
    assert_eq!(status, 200, "create session failed: {body}");

    // 1. EnterWorktree
    let enter = run_tool(
        &catalog,
        &authority,
        "EnterWorktree",
        json!({ "name": "e2e-wt" }),
        "call-enter",
    )
    .await
    .expect("EnterWorktree call");
    assert!(!enter.is_error, "EnterWorktree error: {}", enter.content);
    let wt_path = PathBuf::from(enter.structured.unwrap()["worktree_path"].as_str().unwrap());
    assert!(wt_path.is_dir());

    let (status_sess_wt, body_sess_wt) =
        request(address, "GET", &format!("/api/v1/session/{SESSION}"), None).await;
    assert_eq!(status_sess_wt, 200);
    assert_eq!(
        std::fs::canonicalize(body_sess_wt["directory"].as_str().unwrap()).unwrap(),
        std::fs::canonicalize(&wt_path).unwrap(),
        "session directory should switch to active worktree"
    );

    // 2. Write & Read inside active worktree (not parent repo)
    let wt_hello = wt_path.join("hello.txt");
    let write = run_tool(
        &catalog,
        &authority,
        "Write",
        json!({ "file_path": wt_hello.to_string_lossy(), "content": "isolated write\n" }),
        "call-write",
    )
    .await
    .expect("Write inside worktree");
    assert!(!write.is_error, "Write failed: {}", write.content);
    assert!(!repo_root.join("hello.txt").exists());
    assert!(wt_hello.is_file());

    let read_wt = run_tool(
        &catalog,
        &authority,
        "Read",
        json!({ "file_path": wt_hello.to_string_lossy() }),
        "call-read-wt",
    )
    .await
    .expect("Read inside worktree");
    assert!(!read_wt.is_error, "Read failed: {}", read_wt.content);
    assert!(read_wt.content.contains("isolated write"));

    // 3. Parent escape attempt is denied by session_worktree ToolBeforeEvent guard
    let escape = run_tool(
        &catalog,
        &authority,
        "Read",
        json!({ "file_path": repo_root.join("README.md").to_string_lossy() }),
        "call-escape",
    )
    .await;
    assert!(
        escape.is_err(),
        "expected parent workspace Read to be denied inside active worktree, got {escape:?}"
    );

    // 4. HTTP POST /api/v2/worktree/exit dirty gate -> 409 Conflict
    let (status_409, body_409) = request(
        address,
        "POST",
        &format!("/api/v2/worktree/exit?session_id={SESSION}"),
        Some(json!({ "action": "remove" })),
    )
    .await;
    assert_eq!(status_409, 409, "expected 409 Conflict, got {body_409}");

    // 5. HTTP POST /api/v2/worktree/exit force remove -> 200 OK & cwd restored
    let (status_200, body_200) = request(
        address,
        "POST",
        &format!("/api/v2/worktree/exit?session_id={SESSION}"),
        Some(json!({ "action": "remove", "discard_changes": true })),
    )
    .await;
    assert_eq!(status_200, 200, "expected 200 OK, got {body_200}");
    assert!(!wt_path.exists());

    let (status_sess_orig, body_sess_orig) =
        request(address, "GET", &format!("/api/v1/session/{SESSION}"), None).await;
    assert_eq!(status_sess_orig, 200);
    assert_eq!(
        std::fs::canonicalize(body_sess_orig["directory"].as_str().unwrap()).unwrap(),
        std::fs::canonicalize(&repo_root).unwrap(),
        "session directory should restore to original repo root"
    );

    // Read relative README.md again from restored repo_root
    let read_orig = run_tool(
        &catalog,
        &authority,
        "Read",
        json!({ "file_path": "README.md" }),
        "call-read-orig",
    )
    .await
    .expect("Read after exit");
    assert!(
        !read_orig.is_error,
        "Read after exit failed: {}",
        read_orig.content
    );
    assert!(read_orig.content.contains("hello from main"));

    let _ = stop.send(());
    timeout(DEADLINE, server).await.unwrap().unwrap().unwrap();
}
