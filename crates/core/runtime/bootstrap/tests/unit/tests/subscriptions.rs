//! 验证客户端可持续读取持久事件，并从最后处理的游标恢复订阅。

use crate::{ServerState, router};
use axum::body::{Body, BodyDataStream};
use codeagent_plugin_session_management::storage::SqliteStore;
use futures_util::StreamExt;
use http::{Request, StatusCode};
use serde_json::Value;
use std::time::Duration;
use tokio::{net::TcpListener, time::timeout};
use tokio_tungstenite::{
    MaybeTlsStream, WebSocketStream, connect_async,
    tungstenite::{Error as WebSocketError, client::IntoClientRequest},
};
use tower::ServiceExt;

const SESSION: &str = "stream-session";
const TEST_DEADLINE: Duration = Duration::from_secs(5);

fn store_with_session() -> SqliteStore {
    let store = SqliteStore::open_in_memory().unwrap();
    create_session(&store);
    store
}

fn create_session(store: &SqliteStore) {
    store
        .create_workspace("w", "u", "/workspace", "p", "2026-11-22T00:00:00Z")
        .unwrap();
    store
        .create_session(
            SESSION,
            "w",
            "c",
            "2027-02-20T00:00:00Z",
            "2026-11-22T00:00:00Z",
        )
        .unwrap();
}

fn append(store: &SqliteStore, n: i64) {
    let position = store
        .append_event(
            &format!("evt-{n}"),
            SESSION,
            None,
            "turn.completed",
            1,
            Some("{}"),
            "digest",
            None,
            "2026-11-22T00:00:00Z",
        )
        .unwrap();
    assert_eq!(position.sequence, n);
}

async fn next_sse(body: &mut BodyDataStream, expected_sequence: i64) -> Value {
    let frame = timeout(TEST_DEADLINE, body.next())
        .await
        .expect("SSE event read timed out")
        .expect("SSE disconnected before receiving a committed event")
        .unwrap();
    let frame = std::str::from_utf8(&frame).unwrap();
    assert!(
        frame
            .lines()
            .any(|line| line == format!("id: {SESSION}:{expected_sequence}"))
    );
    assert!(frame.lines().any(|line| line == "event: turn.completed"));
    let data = frame
        .lines()
        .find_map(|line| line.strip_prefix("data: "))
        .expect("SSE frame must contain the durable envelope");
    serde_json::from_str(data).unwrap()
}

async fn next_ws(socket: &mut WebSocketStream<MaybeTlsStream<tokio::net::TcpStream>>) -> Value {
    let frame = timeout(TEST_DEADLINE, socket.next())
        .await
        .expect("WebSocket event read timed out")
        .expect("WebSocket disconnected before receiving a committed event")
        .unwrap();
    serde_json::from_str(frame.to_text().unwrap()).unwrap()
}

#[tokio::test]
async fn sse_replays_multiple_pages_and_then_tails_across_reconnect() {
    let store = store_with_session();
    for sequence in 1..=3 {
        append(&store, sequence);
    }
    let app = router(ServerState::with_storage(store.clone()));
    let request = Request::builder()
        .uri(format!("/api/v1/sessions/{SESSION}/events/stream?limit=1"))
        .header("last-event-id", format!("{SESSION}:1"))
        .body(Body::empty())
        .unwrap();
    let response = app.clone().oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()["content-type"], "text/event-stream");
    let mut body = response.into_body().into_data_stream();
    assert_eq!(next_sse(&mut body, 2).await["sequence"], 2);
    assert_eq!(next_sse(&mut body, 3).await["sequence"], 3);
    append(&store, 4);
    assert_eq!(
        next_sse(&mut body, 4).await["cursor"],
        format!("{SESSION}:4")
    );
    drop(body);

    let reconnected = Request::builder()
        .uri(format!(
            "/api/v1/sessions/{SESSION}/events/stream?cursor={SESSION}:4"
        ))
        .header("last-event-id", format!("{SESSION}:1"))
        .body(Body::empty())
        .unwrap();
    let response = app.oneshot(reconnected).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let mut body = response.into_body().into_data_stream();
    append(&store, 5);
    assert_eq!(next_sse(&mut body, 5).await["sequence"], 5);
}

#[tokio::test]
async fn browser_reconnect_keeps_latest_cursor_when_subscription_url_is_unchanged() {
    let store = store_with_session();
    for sequence in 1..=3 {
        append(&store, sequence);
    }
    let app = router(ServerState::with_storage(store));
    let request = Request::builder()
        .uri(format!(
            "/api/v1/sessions/{SESSION}/events/stream?cursor={SESSION}:1"
        ))
        .header("last-event-id", format!("{SESSION}:2"))
        .body(Body::empty())
        .unwrap();
    let response = app.oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let mut body = response.into_body().into_data_stream();
    assert_eq!(next_sse(&mut body, 3).await["sequence"], 3);
}

#[tokio::test]
async fn sse_rejects_a_header_cursor_from_another_session() {
    let app = router(ServerState::with_storage(store_with_session()));
    let request = Request::builder()
        .uri(format!(
            "/api/v1/sessions/{SESSION}/events/stream?cursor={SESSION}:0"
        ))
        .header("last-event-id", "another-session:2")
        .body(Body::empty())
        .unwrap();
    assert_eq!(
        app.oneshot(request).await.unwrap().status(),
        StatusCode::BAD_REQUEST
    );
}

#[tokio::test]
async fn future_cursor_is_rejected_and_zero_is_valid_for_empty_session() {
    let store = store_with_session();
    let app = router(ServerState::with_storage(store.clone()));
    let event_path = format!("/api/v1/sessions/{SESSION}/events");
    let zero = Request::builder()
        .uri(format!("{event_path}?cursor={SESSION}:0"))
        .body(Body::empty())
        .unwrap();
    assert_eq!(
        app.clone().oneshot(zero).await.unwrap().status(),
        StatusCode::OK
    );

    append(&store, 1);
    for path in [event_path.clone(), format!("{event_path}/stream")] {
        let future = Request::builder()
            .uri(format!("{path}?cursor={SESSION}:2"))
            .body(Body::empty())
            .unwrap();
        assert_eq!(
            app.clone().oneshot(future).await.unwrap().status(),
            StatusCode::BAD_REQUEST
        );
    }
    let future_header = Request::builder()
        .uri(format!("{event_path}/stream?cursor={SESSION}:1"))
        .header("last-event-id", format!("{SESSION}:2"))
        .body(Body::empty())
        .unwrap();
    assert_eq!(
        app.oneshot(future_header).await.unwrap().status(),
        StatusCode::BAD_REQUEST
    );
}

#[tokio::test]
async fn configured_bearer_is_required_for_event_http_and_sse() {
    let mut state = ServerState::with_storage(store_with_session());
    state.auth_token = Some("event-secret".into());
    let app = router(state);
    for suffix in ["", "/stream"] {
        for (bearer, status) in [
            (None, StatusCode::UNAUTHORIZED),
            (Some("Bearer wrong"), StatusCode::UNAUTHORIZED),
            (Some("Bearer event-secret"), StatusCode::OK),
        ] {
            let mut request =
                Request::builder().uri(format!("/api/v1/sessions/{SESSION}/events{suffix}"));
            if let Some(bearer) = bearer {
                request = request.header("authorization", bearer);
            }
            let response = app
                .clone()
                .oneshot(request.body(Body::empty()).unwrap())
                .await
                .unwrap();
            assert_eq!(response.status(), status);
            if status == StatusCode::UNAUTHORIZED {
                assert_eq!(response.headers()["www-authenticate"], "Bearer");
            }
        }
    }
}

#[tokio::test]
async fn sequence_gap_is_reported_without_delivering_later_facts() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("events.sqlite");
    let store = SqliteStore::open(&path).unwrap();
    create_session(&store);
    append(&store, 1);
    append(&store, 2);
    let app = router(ServerState::with_storage(store));
    let event_path = format!("/api/v1/sessions/{SESSION}/events");
    let request = Request::builder()
        .uri(format!("{event_path}/stream?limit=1"))
        .body(Body::empty())
        .unwrap();
    let response = app.clone().oneshot(request).await.unwrap();
    let mut body = response.into_body().into_data_stream();
    assert_eq!(next_sse(&mut body, 1).await["sequence"], 1);

    // 模拟游标之后的一段历史缺失，后续事件仍在数据库中。
    rusqlite::Connection::open(path)
        .unwrap()
        .execute("UPDATE events SET sequence = 3 WHERE sequence = 2", [])
        .unwrap();
    let next = timeout(TEST_DEADLINE, body.next()).await.unwrap().unwrap();
    assert!(next.is_err());
    for suffix in ["", "/stream"] {
        for sequence in [1, 2] {
            let request = Request::builder()
                .uri(format!("{event_path}{suffix}?cursor={SESSION}:{sequence}"))
                .body(Body::empty())
                .unwrap();
            let response = app.clone().oneshot(request).await.unwrap();
            assert_eq!(response.status(), StatusCode::CONFLICT);
        }
    }
}

#[tokio::test]
async fn websocket_and_sse_continue_on_the_same_committed_event_sequence() {
    let store = store_with_session();
    append(&store, 1);
    append(&store, 2);
    let mut state = ServerState::with_storage(store.clone());
    state.auth_token = Some("event-secret".into());
    let app = router(state);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn({
        let app = app.clone();
        async move { axum::serve(listener, app).await.unwrap() }
    });
    let url = format!("ws://{addr}/api/v1/sessions/{SESSION}/events/ws");
    let unauthenticated = timeout(TEST_DEADLINE, connect_async(&url)).await.unwrap();
    let Err(WebSocketError::Http(unauthenticated)) = unauthenticated else {
        panic!("WebSocket connection without Bearer token was not rejected");
    };
    assert_eq!(unauthenticated.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(unauthenticated.headers()["www-authenticate"], "Bearer");

    let mut future_cursor = format!("{url}?cursor={SESSION}:3")
        .into_client_request()
        .unwrap();
    future_cursor
        .headers_mut()
        .insert("authorization", "Bearer event-secret".parse().unwrap());
    let future_cursor = timeout(TEST_DEADLINE, connect_async(future_cursor))
        .await
        .unwrap();
    let Err(WebSocketError::Http(future_cursor)) = future_cursor else {
        panic!("future WebSocket cursor was not rejected");
    };
    assert_eq!(future_cursor.status(), StatusCode::BAD_REQUEST);

    let mut authenticated = format!("{url}?limit=1&cursor={SESSION}:1")
        .into_client_request()
        .unwrap();
    authenticated
        .headers_mut()
        .insert("authorization", "Bearer event-secret".parse().unwrap());
    let (mut socket, upgrade) = timeout(TEST_DEADLINE, connect_async(authenticated))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(upgrade.status(), StatusCode::SWITCHING_PROTOCOLS);
    let request = Request::builder()
        .uri(format!(
            "/api/v1/sessions/{SESSION}/events/stream?limit=1&cursor={SESSION}:1"
        ))
        .header("authorization", "Bearer event-secret")
        .body(Body::empty())
        .unwrap();
    let response = app.oneshot(request).await.unwrap();
    let mut body = response.into_body().into_data_stream();
    assert_eq!(next_ws(&mut socket).await, next_sse(&mut body, 2).await);
    append(&store, 3);
    assert_eq!(next_ws(&mut socket).await, next_sse(&mut body, 3).await);
    timeout(TEST_DEADLINE, socket.close(None))
        .await
        .unwrap()
        .unwrap();
    let close = timeout(TEST_DEADLINE, socket.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(close.is_close());
    server.abort();
}
