//! 使用真实回环 WebSocket 验证控制帧及持久事实。

use codeagent_plugin_session_management::storage::SqliteStore;
use core_bootstrap::{
    LocalService, ServerState,
    device_credentials::{DeviceCredentials, TokenScope},
    router,
};
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use std::{net::SocketAddr, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    sync::oneshot,
    task::JoinHandle,
    time::timeout,
};
use tokio_tungstenite::{
    MaybeTlsStream, WebSocketStream, connect_async,
    tungstenite::{Message, client::IntoClientRequest},
};

const TOKEN: &str = "websocket-test-token";
const NOW: &str = "2026-11-22T00:00:00Z";
const TIMEOUT: Duration = Duration::from_secs(3);
type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;

#[path = "websocket_controls/browser_ticket.rs"]
mod browser_ticket;
#[path = "websocket_controls/queue_capacity.rs"]
mod queue_capacity;
#[path = "websocket_controls/storage_health.rs"]
mod storage_health;
#[path = "websocket_controls/subscribe.rs"]
mod subscribe;
#[path = "websocket_controls/write_lock.rs"]
mod write_lock;

struct RunningService {
    addr: SocketAddr,
    stop: oneshot::Sender<()>,
    job: JoinHandle<std::io::Result<()>>,
    store: SqliteStore,
    credentials: Option<DeviceCredentials>,
    directory: tempfile::TempDir,
}

impl RunningService {
    async fn start(maintenance: bool) -> Self {
        Self::start_with_profile(
            maintenance,
            &codeagent_plugin_configuration_and_feature_flags::Profile::default(),
        )
        .await
    }

    async fn start_with_profile(
        maintenance: bool,
        profile: &codeagent_plugin_configuration_and_feature_flags::Profile,
    ) -> Self {
        let directory = tempfile::tempdir().unwrap();
        let db = directory.path().join("db");
        std::fs::create_dir(&db).unwrap();
        let store = SqliteStore::open(db.join("codeagent.sqlite")).unwrap();
        store
            .create_workspace(
                "w",
                "local-user",
                "../../crates/core/runtime/bootstrap",
                "policy",
                NOW,
            )
            .unwrap();
        for session_id in ["alpha", "beta"] {
            store
                .create_session(
                    session_id,
                    "w",
                    "config-default",
                    "2027-02-20T00:00:00Z",
                    NOW,
                )
                .unwrap();
            store
                .create_branch(
                    &format!("branch-{session_id}"),
                    session_id,
                    None,
                    "genesis",
                    "config-default",
                    "{}",
                    NOW,
                )
                .unwrap();
        }
        if maintenance {
            store
                .save_snapshot("invalid", "alpha", 0, "{}", "digest", "foreign-schema", NOW)
                .unwrap();
        }
        Self::listen(directory, store, profile).await
    }

    async fn listen(
        directory: tempfile::TempDir,
        store: SqliteStore,
        profile: &codeagent_plugin_configuration_and_feature_flags::Profile,
    ) -> Self {
        let service = LocalService::open_with_profile(
            directory.path(),
            "127.0.0.1:0".parse().unwrap(),
            TOKEN,
            profile,
        )
        .await
        .unwrap();
        let addr = service.local_addr().unwrap();
        let credentials = service.device_credentials();
        let (stop, stopped) = oneshot::channel();
        let job = tokio::spawn(service.serve_until(async {
            let _ = stopped.await;
        }));
        Self {
            addr,
            stop,
            job,
            store,
            credentials,
            directory,
        }
    }

    async fn connect(&self, session_id: &str) -> Socket {
        connect(self.addr, session_id).await
    }

    async fn shutdown(self) {
        self.stop.send(()).unwrap();
        timeout(TIMEOUT, self.job).await.unwrap().unwrap().unwrap();
    }
}

async fn connect(addr: SocketAddr, session_id: &str) -> Socket {
    connect_with_secret(addr, session_id, TOKEN).await
}

async fn connect_with_secret(addr: SocketAddr, session_id: &str, secret: &str) -> Socket {
    connect_with_headers(addr, session_id, secret, None).await
}

async fn connect_with_headers(
    addr: SocketAddr,
    session_id: &str,
    secret: &str,
    browser: Option<(&str, Option<&str>)>,
) -> Socket {
    let mut request = format!("ws://{addr}/api/v1/sessions/{session_id}/events/ws")
        .into_client_request()
        .unwrap();
    request
        .headers_mut()
        .insert("authorization", format!("Bearer {secret}").parse().unwrap());
    if let Some((origin, proof)) = browser {
        request
            .headers_mut()
            .insert("origin", origin.parse().unwrap());
        if let Some(proof) = proof {
            request
                .headers_mut()
                .insert("x-codeagent-csrf", proof.parse().unwrap());
        }
    }
    timeout(TIMEOUT, connect_async(request))
        .await
        .unwrap()
        .unwrap()
        .0
}

#[tokio::test]
async fn device_websocket_writes_require_matching_csrf_for_browser_origin_only() {
    let service = RunningService::start(false).await;
    let credentials = service.credentials.as_ref().unwrap();
    credentials
        .register_device("browser", "local-user", "test-browser")
        .unwrap();
    let device = credentials
        .issue_token(
            "browser",
            &[TokenScope::Read, TokenScope::Write],
            TIMEOUT * 10,
        )
        .unwrap();
    let token = device.expose_secret();
    let proof = credentials.browser_csrf_proof(token);
    let origin = format!("http://{}", service.addr);

    // 签发凭据的 Read/Write 仅用于浏览器委托，原凭据不能升级到事件连接。
    let issuer = credentials
        .issue_token(
            "browser",
            &[TokenScope::Bootstrap, TokenScope::Read, TokenScope::Write],
            TIMEOUT * 10,
        )
        .unwrap();
    let mut handshake = format!("ws://{}/api/v1/sessions/alpha/events/ws", service.addr)
        .into_client_request()
        .unwrap();
    handshake.headers_mut().insert(
        "authorization",
        format!("Bearer {}", issuer.expose_secret())
            .parse()
            .unwrap(),
    );
    assert!(
        matches!(timeout(TIMEOUT, connect_async(handshake)).await.unwrap(),
        Err(tokio_tungstenite::tungstenite::Error::Http(response)) if response.status() == 401)
    );

    for proof in [None, Some("invalid-proof")] {
        let mut socket =
            connect_with_headers(service.addr, "alpha", token, Some((&origin, proof))).await;
        let response = command(&mut socket, &submit("alpha", "missing-browser-proof")).await;
        assert_eq!(response["type"], "error");
        assert_eq!(response["payload"]["status"], 403);
        assert_eq!(service.store.event_head("alpha").unwrap(), Some(0));
    }

    let mut browser =
        connect_with_headers(service.addr, "alpha", token, Some((&origin, Some(&proof)))).await;
    assert_eq!(
        command(&mut browser, &submit("alpha", "with-browser-proof")).await["type"],
        "turn_accepted"
    );
    let mut native = connect_with_secret(service.addr, "alpha", token).await;
    assert_eq!(
        command(&mut native, &submit("alpha", "native-device")).await["type"],
        "turn_accepted"
    );
    let mut launcher =
        connect_with_headers(service.addr, "beta", TOKEN, Some((&origin, None))).await;
    assert_eq!(
        command(&mut launcher, &submit("beta", "launcher")).await["type"],
        "turn_accepted"
    );
    drop((browser, native, launcher));
    service.shutdown().await;
}

async fn http_submit(addr: SocketAddr, session: &str, request_id: &str) -> (Vec<u8>, Value) {
    let payload = json!({
        "request_id": request_id,
        "idempotency_key": format!("key-{request_id}"),
        "input": "hello"
    });
    http_post(
        addr,
        &format!("/api/v1/sessions/{session}/turns"),
        &payload,
        TIMEOUT,
    )
    .await
}

async fn http_post(
    addr: SocketAddr,
    path: &str,
    payload: &Value,
    deadline: Duration,
) -> (Vec<u8>, Value) {
    let request_id = payload["request_id"].as_str().unwrap_or("<none>");
    timeout(deadline, async {
        let mut socket = TcpStream::connect(addr).await.unwrap();
        let payload = payload.to_string();
        let head = format!(
            "POST {path} HTTP/1.1\r\nHost: {addr}\r\nAuthorization: Bearer {TOKEN}\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n",
            payload.len()
        );
        socket.write_all(head.as_bytes()).await.unwrap();
        socket.write_all(payload.as_bytes()).await.unwrap();
        let mut data = Vec::new();
        socket.read_to_end(&mut data).await.unwrap();
        let offset = data.windows(4).position(|window| window == b"\r\n\r\n").unwrap();
        let payload = serde_json::from_slice(&data[offset + 4..]).unwrap();
        (data, payload)
    }).await.unwrap_or_else(|_| panic!("HTTP POST {path} for {request_id} timed out after {deadline:?}"))
}

async fn command(socket: &mut Socket, value: &Value) -> Value {
    send_and_read(socket, value.to_string()).await
}

async fn send_and_read(socket: &mut Socket, frame: String) -> Value {
    send_and_read_before(socket, frame, TIMEOUT).await
}

async fn send_and_read_before(socket: &mut Socket, frame: String, deadline: Duration) -> Value {
    timeout(deadline, async {
        socket.send(Message::Text(frame.into())).await.unwrap();
        loop {
            let message = socket.next().await.unwrap().unwrap();
            let Message::Text(value) = message else {
                continue;
            };
            let value: Value = serde_json::from_str(&value).unwrap();
            if value.get("type").is_some() {
                return value;
            }
        }
    })
    .await
    .expect("WebSocket did not return a command result")
}

fn submit(session_id: &str, request_id: &str) -> Value {
    json!({
        "type": "submit_turn",
        "payload": {
            "session_id": session_id,
            "request_id": request_id,
            "idempotency_key": format!("key-{request_id}"),
            "input": "hello"
        }
    })
}

fn cancel(turn_id: &str, state_version: i64, request_id: &str) -> Value {
    json!({
        "type": "cancel_turn",
        "payload": {
            "turn_id": turn_id,
            "request_id": request_id,
            "idempotency_key": format!("key-{request_id}"),
            "state_version": state_version,
            "reason": "stop"
        }
    })
}

#[tokio::test]
async fn websocket_commands_use_durable_idempotency_and_versioned_cancel() {
    let service = RunningService::start(false).await;
    let mut socket = service.connect("alpha").await;
    let write = submit("alpha", "submit");
    let accepted = command(&mut socket, &write).await;
    assert_eq!(accepted["type"], "turn_accepted");
    assert_eq!(accepted["request_id"], "submit");
    assert_eq!(accepted["payload"]["state"], "Running");
    let turn = accepted["payload"]["turn_id"].as_str().unwrap();
    let version = accepted["payload"]["state_version"].as_i64().unwrap();

    let stale = command(&mut socket, &cancel(turn, version - 1, "stale")).await;
    assert_eq!(stale["type"], "error");
    assert_eq!(stale["request_id"], "stale");
    assert_eq!(stale["payload"]["code"], "conflict");

    let cancelled = command(&mut socket, &cancel(turn, version, "cancel")).await;
    assert_eq!(cancelled["type"], "turn_accepted");
    assert_eq!(cancelled["payload"]["state"], "Cancelled");
    assert_eq!(command(&mut socket, &write).await, accepted);
    let (http, http_receipt) = http_submit(service.addr, "alpha", "submit").await;
    assert!(http.starts_with(b"HTTP/1.1 202"));
    assert_eq!(http_receipt, accepted["payload"]);
    assert_eq!(
        service.store.load_turn(turn).unwrap().unwrap().state,
        "Cancelled"
    );
    drop(socket);
    service.shutdown().await;
}

#[tokio::test]
async fn websocket_and_http_consume_the_same_write_budget() {
    let profile = codeagent_plugin_configuration_and_feature_flags::Profile::from_yaml(
        "test",
        "rate_limit:\n  token_bucket_capacity: 1\n  token_bucket_refill_per_second: 1\n",
    )
    .unwrap();
    let service = RunningService::start_with_profile(false, &profile).await;
    let mut socket = service.connect("alpha").await;
    assert_eq!(
        command(&mut socket, &submit("alpha", "first")).await["type"],
        "turn_accepted"
    );
    let (response, error) = http_submit(service.addr, "alpha", "second").await;
    assert!(response.starts_with(b"HTTP/1.1 429"));
    assert_eq!(error["code"], "rate_limited");
    assert_eq!(error["retry_after"], 1);
    drop(socket);
    service.shutdown().await;
}

#[tokio::test]
async fn embedded_router_without_production_gate_stays_read_only() {
    let store = SqliteStore::open_in_memory().unwrap();
    store
        .create_workspace(
            "w",
            "local-user",
            "../../crates/core/runtime/bootstrap",
            "policy",
            NOW,
        )
        .unwrap();
    store
        .create_session("alpha", "w", "c", "2027-02-20T00:00:00Z", NOW)
        .unwrap();
    let mut state = ServerState::try_with_storage(store.clone()).unwrap();
    state.auth_token = Some(TOKEN.into());
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let job = tokio::spawn(async move { axum::serve(listener, router(state)).await.unwrap() });
    let mut socket = connect(addr, "alpha").await;
    let rejected = command(&mut socket, &submit("alpha", "disabled")).await;
    assert_eq!(rejected["payload"]["status"], 403);
    assert_eq!(store.event_head("alpha").unwrap(), Some(0));
    job.abort();
}

#[tokio::test]
async fn revoking_device_credentials_closes_an_open_subscription() {
    let service = RunningService::start(false).await;
    let credentials = service.credentials.as_ref().unwrap();
    credentials
        .register_device("cli", "local-user", "keychain:test-cli")
        .unwrap();
    let issued = credentials
        .issue_token(
            "cli",
            &[TokenScope::Read, TokenScope::Write],
            Duration::from_secs(30),
        )
        .unwrap();
    let mut socket = connect_with_secret(service.addr, "alpha", issued.expose_secret()).await;
    let mut logout = TcpStream::connect(service.addr).await.unwrap();
    let request = format!(
        "POST /api/v1/auth/logout HTTP/1.1\r\nHost: {}\r\nAuthorization: Bearer {}\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: 2\r\n\r\n{{}}",
        service.addr,
        issued.expose_secret()
    );
    logout.write_all(request.as_bytes()).await.unwrap();
    let mut receipt = Vec::new();
    timeout(TIMEOUT, logout.read_to_end(&mut receipt))
        .await
        .unwrap()
        .unwrap();
    assert!(receipt.starts_with(b"HTTP/1.1 204"));
    let close = timeout(TIMEOUT, socket.next())
        .await
        .expect("revoked device subscription stayed open");
    assert!(matches!(close, Some(Ok(Message::Close(_)))));
    drop(socket);
    service.shutdown().await;
}

#[tokio::test]
async fn registered_read_scope_can_subscribe_but_cannot_submit() {
    let service = RunningService::start(false).await;
    let credentials = service.credentials.as_ref().unwrap();
    credentials
        .register_device("viewer", "local-user", "keychain:test-viewer")
        .unwrap();
    let issued = credentials
        .issue_token("viewer", &[TokenScope::Read], Duration::from_secs(30))
        .unwrap();
    let mut socket = connect_with_secret(service.addr, "alpha", issued.expose_secret()).await;
    let rejected = command(&mut socket, &submit("alpha", "read-only")).await;
    assert_eq!(rejected["payload"]["status"], 401);
    assert_eq!(service.store.event_head("alpha").unwrap(), Some(0));
    drop(socket);
    service.shutdown().await;
}

#[tokio::test]
async fn upgraded_device_socket_cannot_write_after_session_ownership_changes() {
    let service = RunningService::start(false).await;
    let credentials = service.credentials.as_ref().unwrap();
    credentials
        .register_device("cli", "local-user", "keychain:test-cli")
        .unwrap();
    let issued = credentials
        .issue_token(
            "cli",
            &[TokenScope::Read, TokenScope::Write],
            Duration::from_secs(30),
        )
        .unwrap();
    let mut socket = connect_with_secret(service.addr, "alpha", issued.expose_secret()).await;
    {
        let database =
            rusqlite::Connection::open(service.directory.path().join("db/codeagent.sqlite"))
                .unwrap();
        database
            .execute(
                "UPDATE workspaces SET owner_id='another-owner' WHERE workspace_id='w'",
                [],
            )
            .unwrap();
    }
    // 写入前的校验和定时读复验都可首先发现身份不匹配。
    timeout(TIMEOUT, async {
        let sent = socket
            .send(Message::Text(
                submit("alpha", "owner-changed").to_string().into(),
            ))
            .await;
        if sent.is_ok() {
            match socket.next().await {
                Some(Ok(Message::Text(reply))) => {
                    let reply: Value = serde_json::from_str(&reply).unwrap();
                    assert_eq!(reply["payload"]["status"], 404);
                }
                Some(Ok(Message::Close(_))) | None => {}
                Some(Err(tokio_tungstenite::tungstenite::Error::Io(error)))
                    if error.kind() == std::io::ErrorKind::ConnectionReset =>
                {
                    // 权限复验先关闭连接时，尚未读取的控制帧可能使 TCP 返回 RST。
                }
                unexpected => panic!("unexpected WebSocket response: {unexpected:?}"),
            }
        }
    })
    .await
    .unwrap();
    assert_eq!(service.store.event_head("alpha").unwrap(), Some(0));
    drop(socket);
    service.shutdown().await;
}

#[tokio::test]
async fn websocket_rejects_other_sessions_and_keeps_connection_after_invalid_frames() {
    let service = RunningService::start(false).await;
    let mut alpha = service.connect("alpha").await;
    let mut beta = service.connect("beta").await;

    let invalid = send_and_read(&mut alpha, r#"{"type":"submit_turn","payload":{}}"#.into()).await;
    assert_eq!(invalid["payload"]["code"], "validation");
    let unbound = command(&mut alpha, &submit("beta", "outside")).await;
    assert_eq!(unbound["payload"]["status"], 403);

    let outside_turn = command(&mut beta, &submit("beta", "other")).await;
    let turn = outside_turn["payload"]["turn_id"].as_str().unwrap();
    let version = outside_turn["payload"]["state_version"].as_i64().unwrap();
    let rejected = command(&mut alpha, &cancel(turn, version, "outside-cancel")).await;
    assert_eq!(rejected["payload"]["status"], 404);
    assert_eq!(
        service.store.load_turn(turn).unwrap().unwrap().state,
        "Running"
    );
    assert_eq!(
        command(&mut alpha, &submit("alpha", "inside")).await["type"],
        "turn_accepted"
    );
    drop((alpha, beta));
    service.shutdown().await;
}

#[tokio::test]
async fn websocket_rejects_unknown_command_fields_before_writing() {
    let service = RunningService::start(false).await;
    let mut socket = service.connect("alpha").await;
    let mut command_with_unknown_field = submit("alpha", "unknown-field");
    command_with_unknown_field["payload"]["unknown"] = json!(true);
    let rejected = command(&mut socket, &command_with_unknown_field).await;
    assert_eq!(rejected["payload"]["status"], 400);
    assert_eq!(service.store.event_head("alpha").unwrap(), Some(0));

    assert_eq!(
        command(&mut socket, &submit("alpha", "unknown-field")).await["type"],
        "turn_accepted"
    );
    drop(socket);
    service.shutdown().await;
}

#[tokio::test]
async fn websocket_commands_respect_service_maintenance() {
    let service = RunningService::start(true).await;
    let mut socket = service.connect("alpha").await;
    let rejected = command(&mut socket, &submit("alpha", "maintenance")).await;
    assert_eq!(rejected["type"], "error");
    assert_eq!(rejected["payload"]["status"], 503);
    assert_eq!(service.store.event_head("alpha").unwrap(), Some(0));
    drop(socket);
    service.shutdown().await;
}
