//! 会话 `cd` 与 Worktree 切换后 git 分支信息的真实黑盒。
//!
//! 使用真实 `LocalService` 组合根、真实 HTTP 与真实 JSONL 转录：创建会话并写入消息让其落盘，
//! 在真实 git 仓库之间执行 `cd`、进入/退出 Worktree 与会话恢复，断言：
//! - `cd` 返回的会话对象带上更新后的 `gitBranch`（与 `GET /session` 同一投影链路）；
//! - `cd` 返回前分支元数据已同步刷新，紧接着的 `GET /session` 立即读到新分支；
//! - 进入/退出 Worktree 返回前分支元数据已同步更新，`GET /session` 立即读到对应分支；
//! - 会话重启恢复 Worktree 后分支最终稳定为 Worktree 分支，不会被恢复时的原始目录探测覆盖。

use context_management_contracts::session::service::SessionWorktreeService;
use context_management_contracts::session::session::CreateSessionParams;
use context_management_contracts::session::{
    ConversationMessage, ConversationMessageExt, Message, MessageBlock, MessageId,
};
use core_bootstrap::LocalService;
use core_contracts::SessionId;
use serde_json::{Value, json};
use std::net::SocketAddr;
use std::path::Path;
use std::process::Command;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::oneshot;
use tokio::time::timeout;

const TOKEN: &str = "session-cd-gitbranch-blackbox";
const DEADLINE: Duration = Duration::from_secs(20);

fn loopback() -> SocketAddr {
    "127.0.0.1:0".parse().unwrap()
}

async fn request(addr: SocketAddr, method: &str, uri: &str, body: &str) -> (u16, Value) {
    let mut io = TcpStream::connect(addr).await.unwrap();
    let headers = format!("Authorization: Bearer {TOKEN}\r\nContent-Type: application/json\r\n");
    let request = format!(
        "{method} {uri} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\
         Content-Length: {}\r\n{headers}\r\n{body}",
        body.len()
    );
    io.write_all(request.as_bytes()).await.unwrap();
    let mut response = String::new();
    timeout(DEADLINE, io.read_to_string(&mut response))
        .await
        .expect("server did not answer in time")
        .unwrap();
    let (head, body) = response.split_once("\r\n\r\n").unwrap();
    let status = head
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|code| code.parse().ok())
        .unwrap_or_default();
    let json = if body.trim().is_empty() {
        Value::Null
    } else {
        serde_json::from_str(body).unwrap_or_else(|error| panic!("invalid JSON `{body}`: {error}"))
    };
    (status, json)
}

struct Server {
    addr: SocketAddr,
    stop: Option<oneshot::Sender<()>>,
    job: Option<tokio::task::JoinHandle<std::io::Result<()>>>,
}

impl Server {
    async fn start(service: LocalService) -> Self {
        let addr = service.local_addr().unwrap();
        let (stop, stopped) = oneshot::channel::<()>();
        let job = tokio::spawn(service.serve_until(async move {
            let _ = stopped.await;
        }));
        let server = Self {
            addr,
            stop: Some(stop),
            job: Some(job),
        };
        server.wait_ready().await;
        server
    }

    async fn wait_ready(&self) {
        for _ in 0_i32..100_i32 {
            let (status, _) = request(self.addr, "GET", "/health", "").await;
            if status == 200_u16 {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("core did not become ready");
    }

    async fn get_session(&self, session_id: &str) -> (u16, Value) {
        request(
            self.addr,
            "GET",
            &format!("/api/v2/session/{session_id}"),
            "",
        )
        .await
    }

    async fn shutdown(mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        if let Some(job) = self.job.take() {
            timeout(DEADLINE, job)
                .await
                .expect("core did not stop in time")
                .unwrap()
                .unwrap();
        }
    }
}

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

fn init_repo(path: &Path, branch: &str) {
    std::fs::create_dir_all(path).unwrap();
    git(path, &["init", "-b", branch]);
    git(path, &["config", "user.email", "test@example.com"]);
    git(path, &["config", "user.name", "Test User"]);
    std::fs::write(path.join("README.md"), format!("{branch}\n")).unwrap();
    git(path, &["add", "."]);
    git(path, &["commit", "-m", "init"]);
}

async fn create_materialized_session(service: &LocalService, work: &Path, session_id: &SessionId) {
    let sessions = service.session_service().unwrap();
    let id = session_id.clone();
    let cwd = work.to_path_buf();
    sessions
        .call_async(move |service, _| async move {
            service
                .api
                .create_session(CreateSessionParams {
                    session_id: Some(id.clone()),
                    cwd: Some(cwd.clone()),
                    ..Default::default()
                })
                .await
                .unwrap();
            let mut body = ConversationMessage::new(vec![MessageBlock::Text {
                text: "hello".into(),
            }]);
            body.head.id = MessageId("m1".into());
            service
                .api
                .append_message(&id, Message::User(body), None)
                .await
                .unwrap();
        })
        .await
        .unwrap();
}

fn percent_encode(raw: &str) -> String {
    let mut out = String::new();
    for byte in raw.as_bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(char::from(*byte));
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

async fn wait_for_branch(server: &Server, session_id: &str, expected: Option<&str>) -> Value {
    let expected = expected.map(|branch| json!(branch));
    timeout(DEADLINE, async {
        loop {
            let (status, body) = server.get_session(session_id).await;
            assert_eq!(status, 200_u16, "{body}");
            if body.get("gitBranch") == expected.as_ref() {
                return body;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("session gitBranch never became {expected:?}"))
}

#[tokio::test]
async fn cd_refreshes_git_branch_in_metadata_and_response() {
    let data = tempfile::tempdir().unwrap();
    let repos = tempfile::tempdir().unwrap();
    let repo_a = repos.path().join("repo-a");
    let repo_b = repos.path().join("repo-b");
    let detached = repos.path().join("detached");
    init_repo(&repo_a, "branch-a");
    init_repo(&repo_b, "branch-b");
    init_repo(&detached, "detached-base");
    git(&detached, &["checkout", "--detach"]);

    let service = LocalService::open(data.path(), loopback(), TOKEN)
        .await
        .unwrap();
    let session_id = SessionId::from("44444444-4444-4444-8444-444444444444");
    create_materialized_session(&service, &repo_a, &session_id).await;
    let server = Server::start(service).await;
    let sid = session_id.to_string();
    wait_for_branch(&server, &sid, Some("branch-a")).await;

    let body = json!({
        "directory": repo_b.to_string_lossy(),
        "trust": true,
    });
    let (status, cd) = request(
        server.addr,
        "POST",
        &format!("/api/v2/session/{sid}/cd"),
        &body.to_string(),
    )
    .await;
    assert_eq!(status, 200_u16, "{cd}");
    assert_eq!(
        cd["session"]["directory"],
        json!(repo_b.to_string_lossy()),
        "{cd}"
    );
    assert_eq!(cd["session"]["gitBranch"], json!("branch-b"), "{cd}");
    assert_eq!(
        cd["session"]["metadata"]["git_branch"],
        json!("branch-b"),
        "{cd}"
    );
    assert_eq!(cd["directory"], json!(repo_b.to_string_lossy()), "{cd}");

    // 返回后的第一次 GET 不能读到旧分支。
    let (status, detail) = server.get_session(&sid).await;
    assert_eq!(status, 200_u16, "{detail}");
    assert_eq!(
        detail["directory"],
        json!(repo_b.to_string_lossy()),
        "{detail}"
    );
    assert_eq!(detail["gitBranch"], json!("branch-b"), "{detail}");
    assert_eq!(
        detail["metadata"]["git_branch"],
        json!("branch-b"),
        "{detail}"
    );

    // 切到游离 HEAD 的仓库：分支事实明确为 null，响应与紧随其后的查询一致。
    let detached_body = json!({
        "directory": detached.to_string_lossy(),
        "trust": true,
    });
    let (status, cd) = request(
        server.addr,
        "POST",
        &format!("/api/v2/session/{sid}/cd"),
        &detached_body.to_string(),
    )
    .await;
    assert_eq!(status, 200_u16, "{cd}");
    assert!(cd["session"].get("gitBranch").is_some(), "{cd}");
    assert!(cd["session"]["gitBranch"].is_null(), "{cd}");
    let (status, detail) = server.get_session(&sid).await;
    assert_eq!(status, 200_u16, "{detail}");
    assert!(detail.get("gitBranch").is_some(), "{detail}");
    assert!(detail["gitBranch"].is_null(), "{detail}");

    // 再切回仓库 A，恢复为原分支。
    let back_body = json!({
        "directory": repo_a.to_string_lossy(),
        "trust": true,
    });
    let (status, cd) = request(
        server.addr,
        "POST",
        &format!("/api/v2/session/{sid}/cd"),
        &back_body.to_string(),
    )
    .await;
    assert_eq!(status, 200_u16, "{cd}");
    assert_eq!(cd["session"]["gitBranch"], json!("branch-a"), "{cd}");

    server.shutdown().await;
}

#[tokio::test]
async fn create_and_get_return_git_branch_before_first_message() {
    let data = tempfile::tempdir().unwrap();
    let repos = tempfile::tempdir().unwrap();
    let repo = repos.path().join("repo");
    init_repo(&repo, "branch-a");

    let service = LocalService::open(data.path(), loopback(), TOKEN)
        .await
        .unwrap();
    let server = Server::start(service).await;
    let path = format!(
        "/api/v2/session?directory={}",
        percent_encode(&repo.to_string_lossy())
    );
    let (status, created) = request(server.addr, "POST", &path, "{}").await;
    assert_eq!(status, 200_u16, "{created}");
    let sid = created["id"]
        .as_str()
        .expect("created session id")
        .to_owned();
    assert_eq!(created["gitBranch"], json!("branch-a"), "{created}");
    assert_eq!(
        created["metadata"]["git_branch"],
        json!("branch-a"),
        "{created}"
    );

    let (status, detail) = server.get_session(&sid).await;
    assert_eq!(status, 200_u16, "{detail}");
    assert_eq!(detail["gitBranch"], json!("branch-a"), "{detail}");
    assert_eq!(
        detail["metadata"]["git_branch"],
        json!("branch-a"),
        "{detail}"
    );

    // 仅修改标题让会话落盘后，元数据里的分支仍然保留。
    let (status, patched) = request(
        server.addr,
        "PATCH",
        &format!("/api/v2/session/{sid}"),
        &json!({"title": "branch check"}).to_string(),
    )
    .await;
    assert_eq!(status, 200_u16, "{patched}");
    let (status, detail) = server.get_session(&sid).await;
    assert_eq!(status, 200_u16, "{detail}");
    assert_eq!(detail["gitBranch"], json!("branch-a"), "{detail}");
    assert_eq!(
        detail["metadata"]["git_branch"],
        json!("branch-a"),
        "{detail}"
    );

    server.shutdown().await;
}

#[tokio::test]
async fn worktree_enter_exit_and_restore_keep_git_branch_consistent() {
    let data = tempfile::tempdir().unwrap();
    let repos = tempfile::tempdir().unwrap();
    let repo = repos.path().join("repo");
    init_repo(&repo, "main");

    let service = LocalService::open(data.path(), loopback(), TOKEN)
        .await
        .unwrap();
    let session_id = SessionId::from("55555555-5555-4555-8555-555555555555");
    create_materialized_session(&service, &repo, &session_id).await;
    let worktrees = service
        .cordis_context()
        .get::<SessionWorktreeService>()
        .unwrap();
    let server = Server::start(service).await;
    let sid = session_id.to_string();
    wait_for_branch(&server, &sid, Some("main")).await;

    let enter = {
        let id = session_id.clone();
        let worktrees = worktrees.clone();
        worktrees
            .call_async(move |service, _| async move {
                service
                    .api
                    .create_worktree_session(&id, Some("branch-wt".into()))
                    .await
            })
            .await
            .unwrap()
            .unwrap()
    };
    let worktree_branch = enter.persisted.worktree_branch.clone();
    let (status, detail) = server.get_session(&sid).await;
    assert_eq!(status, 200_u16, "{detail}");
    assert_eq!(
        detail["directory"],
        json!(enter.persisted.worktree_path.to_string_lossy()),
        "{detail}"
    );
    assert_eq!(detail["gitBranch"], json!(worktree_branch), "{detail}");

    let exit = json!({"action": "keep"});
    let (status, exited) = request(
        server.addr,
        "POST",
        &format!("/api/v2/worktree/exit?session_id={sid}"),
        &exit.to_string(),
    )
    .await;
    assert_eq!(status, 200_u16, "{exited}");
    let (status, detail) = server.get_session(&sid).await;
    assert_eq!(status, 200_u16, "{detail}");
    assert_eq!(
        detail["directory"],
        json!(repo.to_string_lossy()),
        "{detail}"
    );
    assert_eq!(detail["gitBranch"], json!("main"), "{detail}");

    // 再次进入 Worktree 并重启：恢复后分支应稳定为 Worktree 分支，不能被恢复瞬间对原始目录的
    // 探测结果覆盖。
    let entered = {
        let id = session_id.clone();
        let worktrees = worktrees.clone();
        worktrees
            .call_async(move |service, _| async move {
                service
                    .api
                    .create_worktree_session(&id, Some("restore-wt".into()))
                    .await
            })
            .await
            .unwrap()
            .unwrap()
    };
    let restore_branch = entered.persisted.worktree_branch.clone();
    let restore_path = entered.persisted.worktree_path.clone();
    drop(worktrees);
    server.shutdown().await;

    let restarted = LocalService::open(data.path(), loopback(), TOKEN)
        .await
        .unwrap();
    let sessions = restarted.session_service().unwrap();
    let id = session_id.clone();
    sessions
        .call_async(move |service, _| async move {
            service.api.open_session(&id, None, None).await.unwrap();
        })
        .await
        .unwrap();
    let server = Server::start(restarted).await;
    wait_for_branch(&server, &sid, Some(&restore_branch)).await;
    let (status, detail) = server.get_session(&sid).await;
    assert_eq!(status, 200_u16, "{detail}");
    assert_eq!(
        detail["directory"],
        json!(restore_path.to_string_lossy()),
        "{detail}"
    );
    // 等待晚到的异步刷新有机会执行，确认分支不会再被覆盖回 main。
    tokio::time::sleep(Duration::from_millis(500)).await;
    let (status, detail) = server.get_session(&sid).await;
    assert_eq!(status, 200_u16, "{detail}");
    assert_eq!(detail["gitBranch"], json!(restore_branch), "{detail}");

    let (status, exited) = request(
        server.addr,
        "POST",
        &format!("/api/v2/worktree/exit?session_id={sid}"),
        &exit.to_string(),
    )
    .await;
    assert_eq!(status, 200_u16, "{exited}");
    server.shutdown().await;
}
