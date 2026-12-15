//! 用真实 HTTP、SSE 和两种 WebSocket 检查事件投递观测的访问与连接边界。

use super::{LocalService, TOKEN, get, loopback, request};
use core_bootstrap::{ServerState, device_credentials::TokenScope};
use futures_util::StreamExt;
use serde_json::{Value, json};
use std::{net::SocketAddr, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    net::TcpStream,
    sync::oneshot,
    time::timeout,
};
use tokio_tungstenite::{
    MaybeTlsStream, WebSocketStream, connect_async,
    tungstenite::{Message, client::IntoClientRequest, http::Request},
};

const SESSION: &str = "delivery-private-session";
const TRANSPORTS: [&str; 3] = ["sse", "native_websocket", "browser_websocket"];
const DEADLINE: Duration = Duration::from_secs(6);

#[ignore = "V1 持久 Turn 引擎已由 9fb1d720 下线，夹具等待迁移到 V2 入口"]
#[tokio::test]
async fn event_delivery_counts_live_transports_and_releases_closed_connections() {
    let directory = tempfile::tempdir().unwrap();
    let service = LocalService::open(directory.path(), loopback(), TOKEN)
        .await
        .unwrap();
    let credentials = service.device_credentials().unwrap();
    credentials
        .register_device("delivery-reader", "local-user", "fixture")
        .unwrap();
    let device = credentials
        .issue_token(
            "delivery-reader",
            &[TokenScope::Read],
            Duration::from_secs(60),
        )
        .unwrap();
    let proof = credentials.browser_csrf_proof(device.expose_secret());
    drop(credentials);
    let addr = service.local_addr().unwrap();
    let (stop, stopped) = oneshot::channel();
    let running = tokio::spawn(service.serve_until(async {
        let _ = stopped.await;
    }));

    let launcher = auth(TOKEN);
    let reader = auth(device.expose_secret());
    let denied = get(addr, "/api/v1/status", "").await;
    assert!(denied.starts_with("HTTP/1.1 401"), "{denied}");
    assert!(!denied.contains("event_delivery"));
    let restricted = get(addr, "/api/v1/status", &reader).await;
    assert!(restricted.starts_with("HTTP/1.1 200"), "{restricted}");
    assert!(
        body(&restricted)["observations"]
            .get("event_delivery")
            .is_none()
    );
    assert_delivery(addr, &launcher, [0, 0, 0]).await;

    let created = post(
        addr,
        "/api/v1/sessions",
        &launcher,
        &json!({"session_id": SESSION}),
    )
    .await;
    assert!(created.starts_with("HTTP/1.1 201"), "{created}");
    let events = format!("/api/v1/sessions/{SESSION}/events");
    let mut sse = start_sse(
        addr,
        &format!("/api/v1/event?session_id={SESSION}"),
        &reader,
    )
    .await;
    let queued = post(addr, &format!("/api/v1/sessions/{SESSION}/turns"), &launcher, &json!({
        "request_id":"delivery-request", "idempotency_key":"delivery-idempotency", "input":"private payload"
    })).await;
    assert!(queued.starts_with("HTTP/1.1 202"), "{queued}");

    assert_sse_receives_durable_event(&mut sse).await;
    let mut native = websocket_request(addr, &format!("{events}/ws"));
    native
        .headers_mut()
        .insert("authorization", format!("Bearer {TOKEN}").parse().unwrap());
    let native = socket_with_durable_event(native).await;
    let browser_headers = format!("{reader}Origin: http://{addr}\r\nX-CodeAgent-CSRF: {proof}\r\n");
    let ticket = post(
        addr,
        &format!("{events}/ws-ticket"),
        &browser_headers,
        &json!({}),
    )
    .await;
    assert!(ticket.starts_with("HTTP/1.1 200"), "{ticket}");
    let ticket = body(&ticket);
    let mut browser = websocket_request(addr, &format!("{events}/browser-ws"));
    browser
        .headers_mut()
        .insert("origin", format!("http://{addr}").parse().unwrap());
    browser.headers_mut().insert(
        "sec-websocket-protocol",
        format!(
            "codeagent.v1, ticket.{}",
            ticket["ticket"].as_str().unwrap()
        )
        .parse()
        .unwrap(),
    );
    let browser = socket_with_durable_event(browser).await;
    assert_delivery(addr, &launcher, [1, 1, 1]).await;
    let restricted = get(addr, "/api/v1/status", &reader).await;
    assert!(
        body(&restricted)["observations"]
            .get("event_delivery")
            .is_none()
    );

    drop(sse);
    assert_delivery(addr, &launcher, [0, 1, 1]).await;
    drop(native);
    drop(browser);
    assert_delivery(addr, &launcher, [0, 0, 0]).await;
    stop.send(()).unwrap();
    timeout(DEADLINE, running).await.unwrap().unwrap().unwrap();
}

#[tokio::test]
async fn uninstrumented_router_omits_event_delivery_instead_of_reporting_zero() {
    let listener = tokio::net::TcpListener::bind(loopback()).await.unwrap();
    let addr = listener.local_addr().unwrap();
    let router = core_bootstrap::router(ServerState::with_auth_token(TOKEN));
    let (stop, stopped) = oneshot::channel();
    let running = tokio::spawn(async move {
        axum::serve(listener, router)
            .with_graceful_shutdown(async {
                let _ = stopped.await;
            })
            .await
    });
    let response = get(addr, "/api/v1/status", &auth(TOKEN)).await;
    assert!(response.starts_with("HTTP/1.1 200"), "{response}");
    assert!(
        body(&response)["observations"]
            .get("event_delivery")
            .is_none()
    );
    stop.send(()).unwrap();
    timeout(DEADLINE, running).await.unwrap().unwrap().unwrap();
}

async fn assert_delivery(addr: SocketAddr, headers: &str, active: [u64; 3]) {
    let mut expected = json!({});
    for (transport, count) in TRANSPORTS.into_iter().zip(active) {
        expected[transport] = json!({
            "active_connections": count,
            "sampled_connections": if transport == "sse" { 0 } else { count },
            "pending_durable_events": 0,
            "max_pending_durable_events": 0
        });
    }
    let mut observed = Value::Null;
    let settled = timeout(DEADLINE, async {
        loop {
            let response = get(addr, "/api/v1/status", headers).await;
            assert!(response.starts_with("HTTP/1.1 200"), "{response}");
            assert!(!response.contains(SESSION));
            assert!(!response.contains("private payload"));
            observed = body(&response)["observations"]["event_delivery"].clone();
            if observed == expected {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await;
    assert!(settled.is_ok(), "观测 {observed} 未收敛至 {expected}");
}

async fn start_sse(addr: SocketAddr, path: &str, headers: &str) -> BufReader<TcpStream> {
    let mut socket = BufReader::new(TcpStream::connect(addr).await.unwrap());
    socket
        .get_mut()
        .write_all(format!("GET {path} HTTP/1.1\r\nHost: {addr}\r\n{headers}\r\n").as_bytes())
        .await
        .unwrap();
    timeout(DEADLINE, async {
        let mut line = String::new();
        socket.read_line(&mut line).await.unwrap();
        assert!(line.starts_with("HTTP/1.1 200"), "{line}");
    })
    .await
    .unwrap();
    socket
}

async fn assert_sse_receives_durable_event(socket: &mut BufReader<TcpStream>) {
    timeout(DEADLINE, async {
        let mut line = String::new();
        loop {
            line.clear();
            assert_ne!(socket.read_line(&mut line).await.unwrap(), 0);
            if let Some(json) = line.strip_prefix("data: ") {
                let event: Value = serde_json::from_str(json).unwrap();
                if event["properties"]["sessionID"] == SESSION && event["sourceID"].is_string() {
                    break;
                }
            }
        }
    })
    .await
    .unwrap();
}

fn websocket_request(addr: SocketAddr, path: &str) -> Request<()> {
    format!("ws://{addr}{path}").into_client_request().unwrap()
}

async fn socket_with_durable_event(
    request: Request<()>,
) -> WebSocketStream<MaybeTlsStream<TcpStream>> {
    timeout(DEADLINE, async {
        let (mut socket, _) = connect_async(request).await.unwrap();
        loop {
            if let Message::Text(frame) = socket.next().await.unwrap().unwrap() {
                let event: Value = serde_json::from_str(frame.as_str()).unwrap();
                if event["session_id"] == SESSION
                    && event["sequence"].as_u64().is_some_and(|n| n > 0)
                {
                    return socket;
                }
            }
        }
    })
    .await
    .unwrap()
}

fn auth(secret: &str) -> String {
    format!("Authorization: Bearer {secret}\r\n")
}

async fn post(addr: SocketAddr, path: &str, headers: &str, input: &Value) -> String {
    request(
        addr,
        "POST",
        path,
        &format!("{headers}Content-Type: application/json\r\n"),
        &input.to_string(),
    )
    .await
}

fn body(response: &str) -> Value {
    serde_json::from_str(response.split_once("\r\n\r\n").unwrap().1).unwrap()
}
