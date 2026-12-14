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

#[path = "support/diff_approval.rs"]
mod diff_approval;

async fn run_tool(
    address: SocketAddr,
    catalog: &Arc<ToolRuntimeService>,
    authority: &Arc<ToolAuthority>,
    name: &str,
    args: Value,
    call_id: &str,
) -> Result<ToolResult, String> {
    let (catalog, authority) = (catalog.clone(), authority.clone());
    let (tool_name, id) = (name.to_owned(), call_id.to_owned());
    let call = tokio::spawn(async move {
        run_for_session(&catalog, &authority, SESSION, &tool_name, args, &id).await
    });
    if matches!(call_id, "call-write" | "call-read-wt" | "call-read-orig") {
        diff_approval::approve_pending(address, call_id, &call).await;
    }
    call.await.expect("session tool invocation")
}

async fn run_for_session(
    catalog: &Arc<ToolRuntimeService>,
    authority: &Arc<ToolAuthority>,
    session: &str,
    name: &str,
    args: Value,
    call_id: &str,
) -> Result<ToolResult, String> {
    let session_id = SessionId::from(session);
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
    unsafe {
        std::env::remove_var("CODEAGENT3_SETTINGS_DIR");
        std::env::set_var("CODEAGENT3_CONFIG_DIR", &config_dir);
    }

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
        Some(json!({ "sessionId": SESSION, "permission_mode":"bypassPermissions" })),
    )
    .await;
    assert_eq!(status, 200, "create session failed: {body}");

    // 1. EnterWorktree
    let enter = run_tool(
        address,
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
        address,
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
        address,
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

    let other_path =
        check_parallel_diffs(address, &catalog, &authority, &repo_root, &wt_path).await;

    // 3. Parent escape attempt is denied by session_worktree ToolBeforeEvent guard
    let escape = run_tool(
        address,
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

    let diff = format!("/api/v1/session/{SESSION}/diff?format=patch");
    let second = format!("/api/v2/session/{OTHER}/diff?format=patch");
    let (status, main_rows) = request(address, "GET", &diff, None).await;
    assert_eq!(status, 200, "{main_rows}");
    assert!(find_patch(&main_rows).contains("+parent checkout"));
    assert!(!main_rows.to_string().contains("other checkout"));
    let (_, peer) = request(address, "GET", &second, None).await;
    assert!(find_patch(&peer).contains("+other checkout"));
    let (status, body) = request(
        address,
        "POST",
        &format!("/api/v2/worktree/exit?session_id={OTHER}"),
        Some(json!({ "action": "remove", "discard_changes": true })),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    assert!(!other_path.exists());

    // Read relative README.md again from restored repo_root
    let read_orig = run_tool(
        address,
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

const OTHER: &str = "8e4cf66a-35f7-4401-abc5-9c85d8081d14";
fn find_patch(rows: &Value) -> String {
    let file = rows
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["path"] == "hello.txt")
        .unwrap_or_else(|| panic!("hello.txt missing: {rows}"));
    assert_eq!(file["status"], "untracked");
    assert_eq!(file["isUntracked"], true);
    file["patch"].as_str().unwrap().to_owned()
}

async fn check_parallel_diffs(
    address: SocketAddr,
    catalog: &Arc<ToolRuntimeService>,
    authority: &Arc<ToolAuthority>,
    repo_root: &Path,
    wt_path: &Path,
) -> PathBuf {
    // 同一个宿主并发查询两个活跃工作树，均与主仓库包含同名文件。
    let dir_q = percent_encode(&repo_root.to_string_lossy());
    let (status, body) = request(
        address,
        "POST",
        &format!("/api/v1/session?directory={dir_q}"),
        Some(json!({ "sessionId": OTHER, "permission_mode":"bypassPermissions" })),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    let enter_other = run_for_session(
        catalog,
        authority,
        OTHER,
        "EnterWorktree",
        json!({ "name": "e2e-other" }),
        "call-enter-other",
    )
    .await
    .unwrap();
    assert!(!enter_other.is_error, "{}", enter_other.content);
    let other_path = PathBuf::from(
        enter_other.structured.unwrap()["worktree_path"]
            .as_str()
            .unwrap(),
    );
    std::fs::write(other_path.join("hello.txt"), "other checkout\n").unwrap();
    std::fs::write(repo_root.join("hello.txt"), "parent checkout\n").unwrap();

    let diff = format!("/api/v1/session/{SESSION}/diff?format=patch");
    let second = format!("/api/v2/session/{OTHER}/diff?format=patch");
    let tree = format!("/api/v2/session/{SESSION}/working-tree-diff");
    let ((status, rows), (peer_status, peer), (tree_status, view)) = tokio::join!(
        request(address, "GET", &diff, None),
        request(address, "GET", &second, None),
        request(address, "GET", &tree, None)
    );
    assert_eq!(status, 200, "{rows}");
    assert_eq!(peer_status, 200, "{peer}");
    assert_eq!(tree_status, 200, "{view}");
    assert!(find_patch(&rows).contains("+isolated write"));
    assert!(find_patch(&peer).contains("+other checkout"));
    let changed = view["files"].as_array().unwrap();
    assert_eq!(
        view["stats"]["filesCount"].as_f64(),
        Some(changed.len() as f64)
    );
    let hello = changed
        .iter()
        .find(|item| item["path"] == "hello.txt")
        .unwrap();
    assert_eq!(hello["hunks"][0]["lines"][0], "+isolated write");
    assert_eq!(hello["linesAdded"].as_f64(), Some(1.0));
    let (status, stats) = request(
        address,
        "GET",
        &format!(
            "/api/v2/session/{SESSION}/diff?directory={}",
            percent_encode(&wt_path.to_string_lossy())
        ),
        None,
    )
    .await;
    assert_eq!(status, 200, "{stats}");
    assert!(
        stats
            .as_array()
            .unwrap()
            .iter()
            .all(|f| f.get("patch").is_none())
    );
    let (status, body) = request(
        address,
        "GET",
        &format!(
            "{tree}?directory={}",
            percent_encode(&other_path.to_string_lossy())
        ),
        None,
    )
    .await;
    assert_eq!(
        status, 400,
        "another session's directory must not override this one: {body}"
    );

    // 移开链接树的标识文件时 Git 会向上找到主仓库，两个查询都必须拒绝这种结果。
    let marker = wt_path.join(".git");
    let saved = wt_path.join(".git.saved");
    std::fs::rename(&marker, &saved).unwrap();
    for url in [&tree, &diff] {
        let (status, value) = request(address, "GET", url, None).await;
        assert!(status >= 400, "{value}");
        assert!(!value.to_string().contains("parent checkout"));
    }
    std::fs::rename(&saved, &marker).unwrap();
    other_path
}
