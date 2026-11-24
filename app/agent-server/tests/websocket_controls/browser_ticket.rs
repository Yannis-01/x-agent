//! 使用真实监听验证浏览器票据只能开启绑定会话的只读连接。

use super::*;
use tokio_tungstenite::tungstenite::{Error, http::StatusCode};

#[tokio::test]
async fn read_only_browser_ticket_is_csrf_bound_single_use_and_revocable() {
    let service = RunningService::start(false).await;
    let credentials = service.credentials.as_ref().unwrap();
    credentials
        .register_device("web", "local-user", "fixture:web")
        .unwrap();
    let device = credentials
        .issue_token("web", &[TokenScope::Read], Duration::from_secs(60))
        .unwrap();
    let secret = device.expose_secret();
    let proof = credentials.browser_csrf_proof(secret);
    let origin = format!("http://{}", service.addr);
    let (status, _) = issue(service.addr, secret, None).await;
    assert_eq!(status, 403);
    let (status, ticket) = issue(service.addr, secret, Some(&proof)).await;
    assert_eq!(status, 200);
    let ticket = ticket["ticket"].as_str().unwrap();
    assert_eq!(ticket.len(), 64);
    assert!(!ticket.contains(secret));
    assert_rejected(
        service.addr,
        "alpha",
        "http://other.example",
        ticket,
        StatusCode::FORBIDDEN,
    )
    .await;
    assert_rejected(
        service.addr,
        "beta",
        &origin,
        ticket,
        StatusCode::UNAUTHORIZED,
    )
    .await;
    let (created, _) = http_submit(service.addr, "alpha", "before-browser").await;
    assert!(created.starts_with(b"HTTP/1.1 202"));
    let head = service.store.event_head("alpha").unwrap();
    let (mut socket, reply) =
        connect_async(browser_request(service.addr, "alpha", &origin, ticket))
            .await
            .unwrap();
    assert_eq!(reply.headers()["sec-websocket-protocol"], "codeagent.v1");
    let message = timeout(TIMEOUT, socket.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let event: Value = serde_json::from_str(message.to_text().unwrap()).unwrap();
    assert_eq!(event["session_id"], "alpha");
    assert!(event["sequence"].as_i64().unwrap() > 0);
    assert_rejected(
        service.addr,
        "alpha",
        &origin,
        ticket,
        StatusCode::UNAUTHORIZED,
    )
    .await;

    // 票据不能升级为写凭据，即使发送与原生 socket 完全相同的命令。
    socket
        .send(Message::Text(
            submit("alpha", "browser-write").to_string().into(),
        ))
        .await
        .unwrap();
    assert_disconnected(&mut socket).await;
    assert_eq!(service.store.event_head("alpha").unwrap(), head);

    let (status, next) = issue(service.addr, secret, Some(&proof)).await;
    assert_eq!(status, 200);
    let (mut socket, _) = connect_async(browser_request(
        service.addr,
        "alpha",
        &origin,
        next["ticket"].as_str().unwrap(),
    ))
    .await
    .unwrap();
    credentials.revoke_token(&device.token_id).unwrap();
    assert_disconnected(&mut socket).await;
    service.shutdown().await;
}

async fn assert_disconnected(socket: &mut Socket) {
    timeout(TIMEOUT, async {
        while let Some(Ok(frame)) = socket.next().await {
            if frame.is_close() {
                return;
            }
        }
    })
    .await
    .expect("browser socket remained open");
}

fn browser_request(
    address: SocketAddr,
    session: &str,
    origin: &str,
    ticket: &str,
) -> tokio_tungstenite::tungstenite::http::Request<()> {
    let mut request = format!("ws://{address}/api/v1/sessions/{session}/events/browser-ws")
        .into_client_request()
        .unwrap();
    request
        .headers_mut()
        .insert("origin", origin.parse().unwrap());
    request.headers_mut().insert(
        "sec-websocket-protocol",
        format!("codeagent.v1, ticket.{ticket}").parse().unwrap(),
    );
    request
}

async fn assert_rejected(
    address: SocketAddr,
    session: &str,
    origin: &str,
    ticket: &str,
    status: StatusCode,
) {
    let Err(Error::Http(response)) =
        connect_async(browser_request(address, session, origin, ticket)).await
    else {
        panic!("browser handshake unexpectedly accepted");
    };
    assert_eq!(response.status(), status);
}

async fn issue(address: SocketAddr, secret: &str, csrf: Option<&str>) -> (u16, Value) {
    let csrf = csrf.map_or_else(String::new, |value| {
        format!("X-CodeAgent-CSRF: {value}\r\n")
    });
    timeout(TIMEOUT, async {
        let mut socket = TcpStream::connect(address).await.unwrap();
        socket.write_all(format!(
            "POST /api/v1/sessions/alpha/events/ws-ticket HTTP/1.1\r\nHost: {address}\r\nOrigin: http://{address}\r\nAuthorization: Bearer {secret}\r\n{csrf}Content-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{{}}"
        ).as_bytes()).await.unwrap();
        let mut response = String::new();
        socket.read_to_string(&mut response).await.unwrap();
        let (headers, body) = response.split_once("\r\n\r\n").unwrap();
        (headers.split_ascii_whitespace().nth(1).unwrap().parse().unwrap(), serde_json::from_str(body).unwrap_or(Value::Null))
    }).await.unwrap()
}
