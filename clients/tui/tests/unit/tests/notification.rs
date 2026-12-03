//! 前台事件不能丢弃已经发出的通知轮询。

use super::*;
use axum::{Json, Router, routing::get};
use serde_json::json;
use std::{sync::Arc, time::Duration};
use tokio::{net::TcpListener, sync::Notify, time::timeout};

#[derive(Default)]
struct ScreenWriter {
    output: Vec<u8>,
    event_written: Arc<Notify>,
    notice_written: Arc<Notify>,
    reconnecting: Arc<Notify>,
    reconnected: Arc<Notify>,
    command_blocked: Arc<Notify>,
    status_written: Arc<Notify>,
}

impl Write for ScreenWriter {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.output.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        let output = String::from_utf8_lossy(&self.output);
        if output.contains("FixtureProjectionEvent") {
            self.event_written.notify_one();
        }
        if output.contains("新通知") {
            self.notice_written.notify_one();
        }
        if output.contains("事件连接中断") {
            self.reconnecting.notify_one();
        }
        if output.contains("已重新订阅") {
            self.reconnected.notify_one();
        }
        if output.contains("重新订阅后重试命令") {
            self.command_blocked.notify_one();
        }
        if output.contains("服务状态 ready") {
            self.status_written.notify_one();
        }
        Ok(())
    }
}

#[tokio::test]
async fn terminal_pauses_commands_then_uses_the_reauthenticated_client() {
    use axum::{extract::Request, middleware};
    use std::sync::Mutex;

    let recorded = Arc::new(Mutex::new(Vec::new()));
    let requests = recorded.clone();
    let routes = Router::new()
        .route(
            "/api/v1/capabilities",
            get(|| async {
                Json(json!({
                    "protocol_version":"codeagent.v1","transports":["http"],"features":[]
                }))
            }),
        )
        .route(
            "/api/v1/status",
            get(|| async { Json(json!({"status":"ready","active_sessions":1})) }),
        )
        .layer(middleware::from_fn(
            move |request: Request, next: middleware::Next| {
                let requests = requests.clone();
                async move {
                    if request.uri().path() != "/api/v1/capabilities" {
                        let token = request.headers()["authorization"]
                            .to_str()
                            .unwrap()
                            .to_owned();
                        requests
                            .lock()
                            .unwrap()
                            .push((request.uri().path().to_owned(), token));
                    }
                    next.run(request).await
                }
            },
        ));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, routes).await.unwrap() });
    let old = Client::connect(address, Some("old")).await.unwrap();
    let refreshed = Client::connect(address, Some("refreshed")).await.unwrap();
    let writer = ScreenWriter::default();
    let reconnecting = writer.reconnecting.clone();
    let blocked = writer.command_blocked.clone();
    let reconnected = writer.reconnected.clone();
    let ready = writer.status_written.clone();
    let mut screen = Screen::new("cached-session".into(), writer);
    let (send_line, mut input) = mpsc::channel(1);
    let (send_event, mut events) = mpsc::channel(1);
    let terminal = tokio::spawn(async move {
        interact(
            old,
            &mut screen,
            &mut input,
            &mut events,
            Updates::default(),
        )
        .await
        .unwrap()
    });
    let deadline = Duration::from_secs(2);
    send_event.send(Update::Retry).await.unwrap();
    timeout(deadline, reconnecting.notified()).await.unwrap();
    send_line.send(Ok("发不出去的旧输入".into())).await.unwrap();
    timeout(deadline, blocked.notified()).await.unwrap();
    send_event
        .send(Update::Reconnected {
            client: Box::new(refreshed),
            snapshot: Box::new(serde_json::from_value(json!({
                "session_id": "cached-session", "state": "Active", "state_version": 0, "last_sequence": 0
            })).unwrap()),
            reset_projection: false,
        })
        .await
        .unwrap();
    timeout(deadline, reconnected.notified()).await.unwrap();
    send_line.send(Ok("/status".into())).await.unwrap();
    timeout(deadline, ready.notified()).await.unwrap();
    send_line.send(Ok("/quit".into())).await.unwrap();
    assert_eq!(
        timeout(deadline, terminal).await.unwrap().unwrap(),
        ExitCode::SUCCESS
    );
    assert_eq!(
        *recorded.lock().unwrap(),
        [
            ("/api/v1/status".into(), "Bearer refreshed".into()),
            (
                "/api/v1/sessions/cached-session/backup".into(),
                "Bearer refreshed".into()
            ),
        ]
    );
    server.abort();
}

#[tokio::test]
async fn polling_survives_a_concurrent_session_event() {
    let pending = Arc::new(Notify::new());
    let timely = Arc::new(Notify::new());
    let observed = pending.clone();
    let release = timely.clone();
    let routes = Router::new()
        .route("/api/v1/capabilities", get(|| async { Json(json!({
            "protocol_version":"codeagent.v1","transports":["http"],"features":["notification_inbox"]
        })) }))
        .route("/api/v1/status", get(|| async { Json(json!({
            "status":"ready","active_sessions":1,"last_successful_full_backup_unix_seconds":null,
        })) }))
        .route("/api/v1/notifications", get(move || {
            let observed = observed.clone();
            let release = release.clone();
            async move {
                observed.notify_one();
                release.notified().await;
                Json(json!({"notifications":[{
                    "notification_id":"notice","event_id":"event","session_id":null,
                    "turn_id":null,"category":"security","state":"pending","occurred_at":"2026-11-23T00:00:00Z",
                    "resource_version":1,"severity":"warning","title":"安全事件","suggested_action":"检查状态"
                }], "next_after":null}))
            }
        }));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        axum::serve(listener, routes).await.unwrap();
    });
    let client = Client::connect(address, Some("fixture-token"))
        .await
        .unwrap();
    let writer = ScreenWriter::default();
    let events_written = writer.event_written.clone();
    let alert_written = writer.notice_written.clone();
    let mut screen = Screen::new("fixture-session".into(), writer);
    let (send_line, mut input) = mpsc::channel(1);
    let (send_event, mut events) = mpsc::channel(1);
    let observing = tokio::spawn(async move {
        interact(
            client,
            &mut screen,
            &mut input,
            &mut events,
            Updates::default(),
        )
        .await
        .unwrap()
    });
    let deadline = Duration::from_secs(2);
    timeout(deadline, pending.notified()).await.unwrap();
    send_event
        .send(Update::Event(Box::new(core_sdk::Event {
            event_id: "fixture-event".into(),
            event_type: "FixtureProjectionEvent".into(),
            event_version: 1,
            durability: core_contracts::Durability::Durable,
            session_id: "fixture-session".into(),
            turn_id: None,
            sequence: Some(1),
            stream_sequence: None,
            cursor: None,
            payload: None,
            payload_digest: None,
            occurred_at: "2026-11-23T00:00:00Z".into(),
        })))
        .await
        .unwrap();
    timeout(deadline, events_written.notified()).await.unwrap();
    timely.notify_one();
    let announced = timeout(deadline, alert_written.notified()).await;
    send_line.send(Ok("/quit".into())).await.unwrap();
    assert_eq!(observing.await.unwrap(), ExitCode::SUCCESS);
    server.abort();
    assert!(
        announced.is_ok(),
        "notification poll was cancelled by the Session event"
    );
}

#[tokio::test]
async fn ordinary_session_exits_on_a_scoped_read_only_status() {
    let routes = Router::new()
        .route("/api/v1/capabilities", get(|| async { Json(json!({
            "protocol_version":"codeagent.v1","transports":["http"],"features":["notification_inbox"]
        })) }))
        .route("/api/v1/status", get(|| async { Json(json!({
            "status":"maintenance","active_sessions":0
        })) }))
        .route("/api/v1/notifications", get(|| async { Json(json!({
            "notifications":[],"next_after":null
        })) }));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, routes).await.unwrap() });
    let client = Client::connect(address, Some("ordinary-test-token"))
        .await
        .unwrap();
    let mut output = Vec::new();
    let mut screen = Screen::new("cached-session".into(), &mut output);
    let (send_line, mut input) = mpsc::channel(1);
    let (_send_event, mut events) = mpsc::channel(1);
    let exit = timeout(
        Duration::from_secs(2),
        interact(
            client,
            &mut screen,
            &mut input,
            &mut events,
            Updates::default(),
        ),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(exit, ExitCode::SUCCESS);
    drop(input);
    assert!(send_line.send(Ok("/approval yes".into())).await.is_err());
    let output = String::from_utf8(output).unwrap();
    assert!(output.contains("codeagent-tui maintenance"));
    server.abort();
}
