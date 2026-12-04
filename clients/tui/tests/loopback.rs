//! 启动真实公开 HTTP 服务，通过标准输入驱动终端客户端。

use axum::{body::Body, extract::Request, middleware, response::Response};
use codeagent_plugin_session_management::storage::SqliteStore;
use core_bootstrap::ServerState;
use core_contracts::{CreateSession, SessionId};
use core_sdk::Client;
use futures_util::StreamExt;
use std::{
    io::{BufRead, BufReader, Write},
    net::SocketAddr,
    process::{Child, Command, Stdio},
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{net::TcpListener, sync::mpsc, time::timeout};

#[path = "loopback/session_lifecycle.rs"]
mod session_lifecycle;
#[path = "loopback/session_recovery.rs"]
mod session_recovery;
#[path = "loopback/session_retention.rs"]
mod session_retention;
#[path = "loopback/submission_replay.rs"]
mod submission_replay;
#[path = "loopback/transient_preview.rs"]
mod transient_preview;

struct Terminal {
    child: Child,
    output: mpsc::UnboundedReceiver<String>,
}

#[path = "loopback/product_update.rs"]
mod product_update;

impl Terminal {
    fn start(address: SocketAddr, session: &str) -> Self {
        let mut child = Command::new(env!("CARGO_BIN_EXE_codeagent-tui"))
            .args(["open", session])
            .env("CODEAGENT_ADDRESS", address.to_string())
            .env("CODEAGENT_BEARER_TOKEN", "terminal-token")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let stdout = child.stdout.take().unwrap();
        let (output, receive) = mpsc::unbounded_channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                if output.send(line).is_err() {
                    break;
                }
            }
        });
        Self {
            child,
            output: receive,
        }
    }

    fn send(&mut self, line: &str) {
        let input = self.child.stdin.as_mut().unwrap();
        writeln!(input, "{line}").unwrap();
        input.flush().unwrap();
    }

    async fn read(&mut self, expected: &str) -> String {
        let mut lines = Vec::new();
        timeout(Duration::from_secs(10), async {
            while let Some(line) = self.output.recv().await {
                if line.contains(expected) {
                    return line;
                }
                lines.push(line);
            }
            panic!("终端已关闭。收到 {lines:?}，预期 {expected:?}");
        })
        .await
        .unwrap_or_else(|_| panic!("收到 {lines:?}，预期 {expected:?}"))
    }
}

impl Drop for Terminal {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[test]
fn bare_terminal_displays_welcome_before_connecting() {
    let output = Command::new(env!("CARGO_BIN_EXE_codeagent-tui"))
        .env("CODEAGENT_ADDRESS", "invalid-address")
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(output.status.success(), "{:?}", output.stderr);
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(stdout.starts_with("CodeAgent\n"));
    assert!(stdout.contains("/quit"));
}

#[tokio::test]
async fn terminal_submits_and_reads_committed_response_through_public_api() {
    let mut server = ServerState::with_storage(SqliteStore::open_in_memory().unwrap());
    server.auth_token = Some("terminal-token".into());
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let subscriptions = Arc::new(Mutex::new(Vec::new()));
    let stream_requests = subscriptions.clone();
    let router = core_bootstrap::router(server.clone()).layer(middleware::from_fn(
        move |request: Request, next: middleware::Next| {
            let first_stream = if request.uri().path().ends_with("/events/stream") {
                let mut received = stream_requests.lock().unwrap();
                received.push(request.uri().query().unwrap().to_owned());
                received.len() == 1
            } else {
                false
            };
            async move {
                let response = next.run(request).await;
                // 首个真实 SSE 帧到达后断开，后续请求继续访问正常路由。
                if first_stream {
                    let (parts, body) = response.into_parts();
                    Response::from_parts(parts, Body::from_stream(body.into_data_stream().take(1)))
                } else {
                    response
                }
            }
        },
    ));
    let service = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let client = Client::connect(address, Some("terminal-token"))
        .await
        .unwrap();
    let session: SessionId = client
        .create_session(&CreateSession {
            request_id: "terminal-test".into(),
            idempotency_key: "terminal-key".into(),
            workspace_id: "workspace-local".into(),
            title: "Terminal test".into(),
            config_profile: "config-default".into(),
        })
        .await
        .unwrap()
        .session_id
        .into();

    let mut terminal = Terminal::start(address, session.as_str());
    terminal.read("已订阅").await;
    terminal.send("请向读者问好");
    let started = terminal.read("TurnAccepted").await;
    let turn = started.split_whitespace().last().unwrap();
    let events = client.read_events(&session, None, 10).await.unwrap();
    let version = events.events.last().unwrap().payload.as_ref().unwrap()["state_version"]
        .as_i64()
        .unwrap();

    server
        .finish_turn_with_output(&turn.into(), version, "你好，读者！\n\u{1b}[2J窗口")
        .unwrap();
    terminal.read("已重新订阅").await;
    terminal.read("你好，读者！").await;
    let sanitized = terminal.read("[2J窗口").await;
    assert!(!sanitized.contains('\u{1b}'));
    let requests = subscriptions.lock().unwrap().clone();
    assert_eq!(requests.len(), 2);
    assert!(requests[0].contains("cursor=session-terminal-test%3A0"));
    assert!(requests[1].contains("cursor=session-terminal-test%3A1"));

    terminal.send("第二轮");
    let second = terminal.read("TurnAccepted").await;
    let turn = second.split_whitespace().last().unwrap();
    terminal.send(&format!("/cancel {turn}"));
    terminal.read("TurnCancelled").await;

    terminal.send("/quit");
    let status = tokio::task::spawn_blocking(move || terminal.child.wait().unwrap());
    assert!(
        timeout(Duration::from_secs(5), status)
            .await
            .unwrap()
            .unwrap()
            .success()
    );
    service.abort();
}
