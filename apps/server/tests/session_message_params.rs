//! `session.messages` 查询参数的真实黑盒：真实 Core 组合根、真实 TCP HTTP、真实 JSONL 转录。
//!
//! 测试用公开的 `SessionService`（不触碰插件内部类型）准备父子会话消息，再只经 HTTP 端点验证
//! `directory`、`workspace`、`role`、`limit`、`before`、`after`、`around`、`expandSubagent`，
//! 以及重启后的 `skipGlobalScan` / `parentSessionId` 定位。

use context_management_contracts::session::service::SessionService;
use context_management_contracts::session::session::CreateSessionParams;
use context_management_contracts::session::{
    ConversationMessage, ConversationMessageExt, Message, MessageBlock, MessageId,
};
use cordis_rs::ServiceRef;
use core_bootstrap::LocalService;
use core_contracts::{SessionId, WorkspaceId};
use serde_json::Value;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::oneshot;
use tokio::time::timeout;

const TOKEN: &str = "session-message-params-blackbox";
const PARENT: &str = "11111111-1111-4111-8111-111111111111";
const CHILD: &str = "22222222-2222-4222-8222-222222222222";
const WORKSPACE: &str = "ws-session-message-params";
const DEADLINE: Duration = Duration::from_secs(20);

fn loopback() -> SocketAddr {
    "127.0.0.1:0".parse().unwrap()
}

async fn request(addr: SocketAddr, method: &str, uri: &str, headers: &str, body: &str) -> String {
    let mut io = TcpStream::connect(addr).await.unwrap();
    let request = format!(
        "{method} {uri} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\
         Content-Length: {}\r\n{headers}\r\n{body}",
        body.len()
    );
    io.write_all(request.as_bytes()).await.unwrap();
    let mut response = String::new();
    timeout(DEADLINE, io.read_to_string(&mut response))
        .await
        .unwrap()
        .unwrap();
    response
}

fn status(response: &str) -> u16 {
    response
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|code| code.parse().ok())
        .unwrap_or_default()
}

fn body(response: &str) -> Value {
    let (_, body) = response.split_once("\r\n\r\n").unwrap();
    serde_json::from_str(body).unwrap_or_else(|error| panic!("invalid JSON `{body}`: {error}"))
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

struct Server {
    addr: SocketAddr,
    auth: String,
    stop: Option<oneshot::Sender<()>>,
    job: Option<tokio::task::JoinHandle<std::io::Result<()>>>,
}

impl Server {
    async fn start(path: &Path) -> Self {
        let service = LocalService::open(path, loopback(), TOKEN).await.unwrap();
        let addr = service.local_addr().unwrap();
        let (stop, stopped) = oneshot::channel::<()>();
        let job = tokio::spawn(service.serve_until(async move {
            let _ = stopped.await;
        }));
        let auth = format!("Authorization: Bearer {TOKEN}\r\nContent-Type: application/json\r\n");
        let server = Self {
            addr,
            auth,
            stop: Some(stop),
            job: Some(job),
        };
        server.wait_ready().await;
        server
    }

    async fn wait_ready(&self) {
        for _ in 0..100_i32 {
            let response = request(self.addr, "GET", "/health", "", "").await;
            if status(&response) == 200_u16 {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("core did not become ready");
    }

    async fn get(&self, path: &str) -> (u16, Value) {
        let response = request(self.addr, "GET", path, &self.auth, "").await;
        (status(&response), body(&response))
    }

    async fn shutdown(mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        if let Some(job) = self.job.take() {
            timeout(DEADLINE, job).await.unwrap().unwrap().unwrap();
        }
    }
}

fn text_message(id: &str, assistant: bool, text: &str) -> Message {
    let mut body = ConversationMessage::new(vec![MessageBlock::Text {
        text: text.to_owned(),
    }]);
    body.head.id = MessageId(id.into());
    if assistant {
        Message::Assistant(body)
    } else {
        Message::User(body)
    }
}

async fn create_session(
    sessions: &ServiceRef<SessionService>,
    work: &Path,
    id: &SessionId,
    parent: Option<&SessionId>,
) {
    let params = CreateSessionParams {
        session_id: Some(id.clone()),
        cwd: Some(work.to_path_buf()),
        workspace_id: Some(WorkspaceId::from(WORKSPACE)),
        parent_session_id: parent.cloned(),
        ..Default::default()
    };
    sessions
        .call_async(move |service, _| async move { service.api.create_session(params).await })
        .await
        .unwrap()
        .unwrap();
}

async fn append_messages(
    sessions: &ServiceRef<SessionService>,
    id: &SessionId,
    messages: Vec<Message>,
) {
    let id = id.clone();
    sessions
        .call_async(move |service, _| async move {
            for message in messages {
                service
                    .api
                    .append_message(&id, message, None)
                    .await
                    .unwrap();
            }
        })
        .await
        .unwrap();
}

async fn seed_sessions(data: &Path) -> (Server, PathBuf) {
    let work = data.join("workspace");
    std::fs::create_dir_all(&work).unwrap();
    let service = {
        let service = LocalService::open(data, loopback(), TOKEN).await.unwrap();
        let sessions = service.session_service().unwrap();
        let parent = SessionId::from(PARENT);
        let child = SessionId::from(CHILD);
        create_session(&sessions, &work, &parent, None).await;
        create_session(&sessions, &work, &child, Some(&parent)).await;
        append_messages(
            &sessions,
            &parent,
            vec![
                text_message("m1", false, "user one"),
                text_message("m2", true, "assistant one"),
                text_message("m3", false, "user two"),
                text_message("m4", true, "assistant two"),
            ],
        )
        .await;
        append_messages(
            &sessions,
            &child,
            vec![
                text_message("c1", false, "child user"),
                text_message("c2", true, "child assistant"),
            ],
        )
        .await;
        service
    };
    (server_from_service(service).await, work)
}

async fn server_from_service(service: LocalService) -> Server {
    let addr = service.local_addr().unwrap();
    let (stop, stopped) = oneshot::channel::<()>();
    let job = tokio::spawn(service.serve_until(async move {
        let _ = stopped.await;
    }));
    let auth = format!("Authorization: Bearer {TOKEN}\r\nContent-Type: application/json\r\n");
    let server = Server {
        addr,
        auth,
        stop: Some(stop),
        job: Some(job),
    };
    server.wait_ready().await;
    server
}

fn ids(messages: &Value) -> Vec<String> {
    messages["data"]
        .as_array()
        .unwrap()
        .iter()
        .map(|message| message["info"]["id"].as_str().unwrap().to_owned())
        .collect()
}

fn assert_invalid(code: u16, body: &Value, query: &str) {
    assert_eq!(code, 400, "{query}: {body}");
    assert_eq!(body["error"]["code"], "invalid_request", "{query}: {body}");
    assert_eq!(
        body["error"]["error_code"], "session.invalid_request",
        "{query}: {body}"
    );
}

async fn assert_role_and_cursors(server: &Server, base: &str, all_ids: &[String]) {
    let (code, all) = server.get(base).await;
    assert_eq!(code, 200, "{all}");
    assert_eq!(ids(&all), all_ids, "{all}");
    assert!(all["cursor"]["previous"].is_null(), "{all}");
    assert!(all["cursor"]["next"].is_null(), "{all}");

    let (code, users) = server.get(&format!("{base}?role=user")).await;
    assert_eq!(code, 200, "{users}");
    assert_eq!(ids(&users), vec!["m1", "m3"]);
    assert!(
        users["data"]
            .as_array()
            .unwrap()
            .iter()
            .all(|message| message["info"]["role"] == "user"),
        "{users}"
    );

    let (code, latest) = server.get(&format!("{base}?limit=2")).await;
    assert_eq!(code, 200, "{latest}");
    assert_eq!(ids(&latest), vec!["m3", "m4"]);
    assert_eq!(latest["cursor"]["previous"], "m3", "{latest}");
    assert!(latest["cursor"]["next"].is_null(), "{latest}");

    let (code, earlier) = server.get(&format!("{base}?before=m3&limit=2")).await;
    assert_eq!(code, 200, "{earlier}");
    assert_eq!(ids(&earlier), vec!["m1", "m2"]);
    assert!(earlier["cursor"]["previous"].is_null(), "{earlier}");
    assert_eq!(earlier["cursor"]["next"], "m2", "{earlier}");

    let (code, later) = server.get(&format!("{base}?after=m2&limit=2")).await;
    assert_eq!(code, 200, "{later}");
    assert_eq!(ids(&later), vec!["m3", "m4"]);
    assert_eq!(later["cursor"]["previous"], "m3", "{later}");
    assert!(later["cursor"]["next"].is_null(), "{later}");

    let (code, around) = server.get(&format!("{base}?around=m2&limit=3")).await;
    assert_eq!(code, 200, "{around}");
    assert_eq!(ids(&around), vec!["m1", "m2", "m3"]);

    let (code, empty) = server.get(&format!("{base}?limit=0")).await;
    assert_eq!(code, 200, "{empty}");
    assert!(ids(&empty).is_empty(), "{empty}");
    assert!(empty["cursor"]["previous"].is_null(), "{empty}");
    assert!(empty["cursor"]["next"].is_null(), "{empty}");
}

async fn assert_bindings_and_errors(server: &Server, base: &str, work: &Path) {
    let directory = percent_encode(&work.to_string_lossy());
    let (code, matched) = server.get(&format!("{base}?directory={directory}")).await;
    assert_eq!(code, 200, "{matched}");
    let (code, matched) = server.get(&format!("{base}?workspace={WORKSPACE}")).await;
    assert_eq!(code, 200, "{matched}");
    let other = percent_encode(&work.parent().unwrap().join("other").to_string_lossy());
    let (code, body) = server
        .get(&format!(
            "{base}?directory={directory}&workspace={WORKSPACE}"
        ))
        .await;
    assert_invalid(code, &body, "directory and workspace together");
    let (code, body) = server.get(&format!("{base}?directory={other}")).await;
    assert_invalid(code, &body, "mismatched directory");
    let (code, body) = server.get(&format!("{base}?workspace=wrong")).await;
    assert_invalid(code, &body, "mismatched workspace");

    for query in [
        "limit=-1",
        "limit=9007199254740992",
        "limit=abc",
        "role=assistant",
        "before=missing",
        "after=missing",
        "around=missing",
        "before=m1&after=m2",
    ] {
        let (code, body) = server.get(&format!("{base}?{query}")).await;
        assert_invalid(code, &body, query);
    }
}

async fn assert_subagent_expansion(server: &Server, base: &str, all_ids: &[String]) {
    let (code, plain) = server.get(&format!("{base}?expandSubagent=false")).await;
    assert_eq!(code, 200, "{plain}");
    assert_eq!(ids(&plain), all_ids, "{plain}");
    let (code, expanded) = server.get(&format!("{base}?expandSubagent=true")).await;
    assert_eq!(code, 200, "{expanded}");
    let entries = expanded["data"].as_array().unwrap();
    let child_entries: Vec<&Value> = entries
        .iter()
        .filter(|message| message["info"]["sessionID"] == CHILD)
        .collect();
    assert_eq!(child_entries.len(), 2_usize, "{expanded}");
    assert_eq!(child_entries[0]["info"]["id"], "c1", "{expanded}");
    assert_eq!(child_entries[1]["info"]["parentID"], "c1", "{expanded}");
    assert!(
        entries
            .iter()
            .any(|message| message["info"]["sessionID"] == PARENT),
        "{expanded}"
    );

    let (code, filtered) = server
        .get(&format!("{base}?expandSubagent=true&role=user&limit=2"))
        .await;
    assert_eq!(code, 200, "{filtered}");
    assert_eq!(ids(&filtered), vec!["m3", "c1"]);
    assert_eq!(filtered["cursor"]["previous"], "m3", "{filtered}");
    assert!(filtered["cursor"]["next"].is_null(), "{filtered}");
}

#[tokio::test]
async fn session_message_query_params_work_over_real_http() {
    let data = tempfile::tempdir().unwrap();
    let path = data.path().canonicalize().unwrap();
    let (server, work) = seed_sessions(&path).await;
    let base = format!("/api/v2/session/{PARENT}/message");
    let all_ids = vec![
        "m1".to_owned(),
        "m2".to_owned(),
        "m3".to_owned(),
        "m4".to_owned(),
    ];
    assert_role_and_cursors(&server, &base, &all_ids).await;
    assert_bindings_and_errors(&server, &base, &work).await;
    assert_subagent_expansion(&server, &base, &all_ids).await;
    server.shutdown().await;
}

#[tokio::test]
async fn skip_global_scan_after_restart_and_parent_assertion_stay_scoped() {
    let data = tempfile::tempdir().unwrap();
    let path = data.path().canonicalize().unwrap();
    let (server, _work) = seed_sessions(&path).await;
    server.shutdown().await;

    let restarted = Server::start(&path).await;
    let child_path = format!("/api/v2/session/{CHILD}/message");
    let (code, child) = restarted
        .get(&format!(
            "{child_path}?parentSessionId={PARENT}&skipGlobalScan=true"
        ))
        .await;
    assert_eq!(code, 200, "{child}");
    assert_eq!(ids(&child), vec!["c1", "c2"]);

    let parent_path = format!("/api/v2/session/{PARENT}/message");
    let (code, body) = restarted
        .get(&format!("{parent_path}?skipGlobalScan=true"))
        .await;
    assert_eq!(code, 404, "{body}");
    assert_eq!(body["error"]["error_code"], "session.not_found", "{body}");

    let (code, recovered) = restarted
        .get(&format!("{parent_path}?skipGlobalScan=false"))
        .await;
    assert_eq!(code, 200, "{recovered}");
    assert_eq!(ids(&recovered), vec!["m1", "m2", "m3", "m4"], "{recovered}");

    let (code, registered) = restarted
        .get(&format!("{parent_path}?skipGlobalScan=true"))
        .await;
    assert_eq!(code, 200, "{registered}");
    restarted.shutdown().await;
}
