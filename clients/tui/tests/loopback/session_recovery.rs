//! 真实终端只结束被隔离的会话，不继续订阅或输出未校验的数据。

use super::*;
use axum::{Json, Router, http::StatusCode, response::IntoResponse, routing::get};
use serde_json::{Value, json};
use std::sync::atomic::{AtomicUsize, Ordering};

const GUIDE: &str = "codeagent-server confirm-session-recovery";

#[tokio::test]
async fn isolated_snapshot_stops_the_terminal_before_event_subscription() {
    for (scenario, requests) in [
        (Scenario::InitialSnapshot, 0),
        (Scenario::InitialConflict, 1),
    ] {
        let (address, captured, service) = serve(scenario).await;
        let mut terminal = Terminal::start(address, "isolated");
        let output = collect(&mut terminal).await;
        assert_guide(&output);
        assert!(!output.contains("已订阅"));
        assert!(!output.contains("输入文字以提交"));
        assert_eq!(captured.streams.load(Ordering::SeqCst), requests);
        assert_eq!(captured.snapshots.load(Ordering::SeqCst), 1);
        service.abort();
    }
}

#[tokio::test]
async fn isolation_after_subscription_clears_preview_and_stops_reconnect() {
    for (scenario, requests) in [
        (Scenario::NextSnapshot, 1),
        (Scenario::ReconnectConflict, 2),
    ] {
        let (address, captured, service) = serve(scenario).await;
        let mut terminal = Terminal::start(address, "isolated");
        let output = collect(&mut terminal).await;
        assert!(output.contains("切断前草稿"), "{output}");
        assert!(output.contains("临时预览已清空"), "{output}");
        assert!(!output.contains("已重新订阅"), "{output}");
        assert_guide(&output);
        assert_eq!(captured.streams.load(Ordering::SeqCst), requests);
        assert_eq!(captured.snapshots.load(Ordering::SeqCst), 2);
        service.abort();
    }
}

#[tokio::test]
async fn isolated_command_response_closes_only_the_active_session() {
    let (address, captured, service) = serve(Scenario::CommandConflict).await;
    let mut terminal = Terminal::start(address, "isolated");
    terminal.read("已订阅").await;
    terminal.send("触发测试的输入");
    let output = collect(&mut terminal).await;
    assert_guide(&output);
    assert_eq!(captured.streams.load(Ordering::SeqCst), 1);
    assert_eq!(captured.commands.load(Ordering::SeqCst), 1);
    service.abort();
}

#[derive(Clone, Copy)]
enum Scenario {
    InitialSnapshot,
    InitialConflict,
    NextSnapshot,
    ReconnectConflict,
    CommandConflict,
}

#[derive(Default)]
struct Captured {
    snapshots: AtomicUsize,
    streams: AtomicUsize,
    commands: AtomicUsize,
}

async fn serve(scenario: Scenario) -> (SocketAddr, Arc<Captured>, tokio::task::JoinHandle<()>) {
    let captured = Arc::new(Captured::default());
    let snapshots = captured.clone();
    let streams = captured.clone();
    let commands = captured.clone();
    let routes = Router::new()
        .route("/api/v1/capabilities", get(|| async { Json(json!({
            "protocol_version":"codeagent.v1","transports":["sse"],"features":[]
        })) }))
        .route("/api/v1/sessions/isolated/snapshot", get(move || {
            let index = snapshots.snapshots.fetch_add(1, Ordering::SeqCst);
            async move {
                let isolated = matches!(scenario, Scenario::InitialSnapshot) ||
                    (index != 0 && matches!(scenario, Scenario::NextSnapshot));
                Json(if isolated { isolated_snapshot() } else { ready_snapshot() })
            }
        }))
        .route("/api/v1/sessions/isolated/events/stream", get(move || {
            let index = streams.streams.fetch_add(1, Ordering::SeqCst);
            async move {
                if matches!(scenario, Scenario::CommandConflict) {
                    return Response::builder().header("content-type", "text/event-stream")
                        .body(Body::from_stream(futures_util::stream::pending::<Result<&'static str, std::io::Error>>())).unwrap();
                }
                if index == 0 && matches!(scenario, Scenario::NextSnapshot | Scenario::ReconnectConflict) {
                    let token = json!({"event_id":"token:1","event_type":"Token","event_version":1,
                        "durability":"transient","session_id":"isolated","turn_id":"turn-local",
                        "stream_sequence":1,"payload":{"text":"切断前草稿","token_index":1,"turn_state_version":2},
                        "occurred_at":"2026-11-22T00:00:00Z"});
                    return ([("content-type", "text/event-stream")], format!("event: Token\ndata: {token}\n\n")).into_response();
                }
                isolation_response()
            }
        }))
        .route("/api/v1/sessions/isolated/turns", axum::routing::post(move || {
            commands.commands.fetch_add(1, Ordering::SeqCst);
            async { isolation_response() }
        }));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let service = tokio::spawn(async move { axum::serve(listener, routes).await.unwrap() });
    (address, captured, service)
}

fn isolation_response() -> Response {
    (StatusCode::CONFLICT, Json(json!({"type":"test","title":"test","status":409,
        "code":"session_recovery_required","detail":"server-detail-should-not-display","retryable":false}))).into_response()
}

fn ready_snapshot() -> Value {
    json!({"session_id":"isolated","state":"Active","state_version":0,"last_sequence":0,
        "snapshot_json":json!({"active_turns":[{"turn_id":"turn-local","state":"Running","state_version":2}]}).to_string()})
}

fn isolated_snapshot() -> Value {
    json!({"session_id":"isolated","state":"RecoveryError","state_version":1,"last_sequence":0,
        "retention_until_unix_seconds":1_806_537_600_u64,
        "recovery":{"state":"RecoveryError","revision":7,"issue_code":"event_integrity","sequence":1}})
}

async fn collect(terminal: &mut Terminal) -> String {
    let output = timeout(Duration::from_secs(6), async {
        let mut output = String::new();
        while let Some(line) = terminal.output.recv().await {
            output.push_str(&line);
            output.push('\n');
        }
        output
    })
    .await
    .expect("会话隔离后终端应结束");
    assert!(terminal.child.wait().unwrap().success());
    output
}

fn assert_guide(output: &str) {
    assert!(output.contains("当前会话已隔离"), "{output}");
    assert!(output.contains(GUIDE), "{output}");
    assert!(!output.contains("服务处于维护状态"), "{output}");
    assert!(!output.contains("2027-04-01T00:00:00Z"), "{output}");
    assert!(
        !output.contains("server-detail-should-not-display"),
        "{output}"
    );
}
