//! Verify live SSE notifications, snapshot recovery and durable HTTP/WebSocket cursors.

use crate::{ServerState, router, tests::sse_bus_support as sse};
use axum::{
    Router,
    body::{Body, BodyDataStream},
};
use codeagent_plugin_session_management::storage::SqliteStore;
use futures_util::StreamExt;
use http::{Request, StatusCode};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::time::Duration;
use tokio::{net::TcpListener, time::timeout};
use tokio_tungstenite::{
    MaybeTlsStream, WebSocketStream, connect_async,
    tungstenite::{Error as WebSocketError, client::IntoClientRequest},
};
use tower::ServiceExt;

const SESSION: &str = "stream-session";
const STREAM: &str = "/api/v1/event?session_id=stream-session";
const SNAPSHOT: &str = "/api/v1/event/snapshot?session_id=stream-session";
const EVENTS: &str = "/api/v1/sessions/stream-session/events";
const BEARER: &str = "Bearer event-secret";
const TEST_DEADLINE: Duration = Duration::from_secs(5);

fn store_with_session() -> SqliteStore {
    let store = SqliteStore::open_in_memory().unwrap();
    create_session(&store);
    store
}

fn create_session(store: &SqliteStore) {
    store
        .create_workspace("w", "local-user", "/workspace", "p", "2026-11-22T00:00:00Z")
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
            "TurnCompleted",
            1,
            Some("{}"),
            &format!("{:x}", Sha256::digest(b"{}")),
            None,
            "2026-11-22T00:00:00Z",
        )
        .unwrap();
    assert_eq!(position.sequence, n);
}

async fn next_sse(body: &mut BodyDataStream, expected_sequence: i64) -> (String, Value) {
    let (cursor, event) = sse::next_event(body, "task.completed").await;
    assert!(
        cursor.is_none(),
        "SSE notifications must not advertise replay cursors"
    );
    let id = event["id"].as_str().unwrap().to_owned();
    assert!(id.starts_with("evt_"));
    let properties = event["properties"].clone();
    assert_eq!(properties["sessionSequence"], expected_sequence);
    assert_eq!(properties["sessionID"], SESSION);
    (id, properties)
}

async fn next_ws(socket: &mut WebSocketStream<MaybeTlsStream<tokio::net::TcpStream>>) -> Value {
    let frame = timeout(TEST_DEADLINE, socket.next())
        .await
        .expect("WebSocket event read timed out")
        .expect("WebSocket disconnected before receiving a committed event")
        .unwrap();
    serde_json::from_str(frame.to_text().unwrap()).unwrap()
}

async fn get_status(app: &Router, path: &str) -> StatusCode {
    app.clone()
        .oneshot(Request::builder().uri(path).body(Body::empty()).unwrap())
        .await
        .unwrap()
        .status()
}

async fn get_json(app: &Router, path: &str, bearer: Option<&str>) -> Value {
    let mut request = Request::builder().uri(path);
    if let Some(bearer) = bearer {
        request = request.header("authorization", bearer);
    }
    let response = app
        .clone()
        .oneshot(request.body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    serde_json::from_slice(&body).unwrap()
}

#[tokio::test]
async fn sse_reconnect_recovers_missed_facts_from_snapshot_then_delivers_live_events() {
    let store = store_with_session();
    let mut state = ServerState::with_storage(store.clone());
    let _bus = sse::mount(&mut state).await;
    let app = router(state);

    let mut first = sse::open(&app, STREAM, None, None).await;
    append(&store, 1);
    let (cursor, _) = next_sse(&mut first, 1).await;
    drop(first);

    append(&store, 2);
    append(&store, 3);
    let snapshot = get_json(&app, SNAPSHOT, None).await;
    assert_eq!(
        snapshot["state"]["sessions"][0]["snapshot"]["last_sequence"],
        3
    );
    let mut replay = sse::open(&app, STREAM, Some(&cursor), None).await;
    sse::next_event(&mut replay, "server.connected").await;
    append(&store, 4);
    let (cursor, _) = next_sse(&mut replay, 4).await;
    drop(replay);

    let mut live = sse::open(&app, STREAM, Some(&cursor), None).await;
    append(&store, 5);
    next_sse(&mut live, 5).await;
}

#[tokio::test]
async fn browser_reconnect_does_not_replay_notifications_from_last_event_id() {
    let store = store_with_session();
    let mut state = ServerState::with_storage(store.clone());
    let _bus = sse::mount(&mut state).await;
    let app = router(state);
    let mut initial = sse::open(&app, STREAM, None, None).await;
    append(&store, 1);
    append(&store, 2);
    next_sse(&mut initial, 1).await;
    let (cursor, _) = next_sse(&mut initial, 2).await;
    drop(initial);
    append(&store, 3);
    let snapshot = get_json(&app, SNAPSHOT, None).await;
    assert_eq!(
        snapshot["state"]["sessions"][0]["snapshot"]["last_sequence"],
        3
    );

    let mut reconnected = sse::open(&app, STREAM, Some(&cursor), None).await;
    sse::next_event(&mut reconnected, "server.connected").await;
    append(&store, 4);
    next_sse(&mut reconnected, 4).await;
}

#[tokio::test]
async fn sse_ignores_legacy_last_event_id_and_announces_the_current_epoch() {
    let store = store_with_session();
    let mut state = ServerState::with_storage(store.clone());
    let _bus = sse::mount(&mut state).await;
    let app = router(state);
    let legacy_cursor = "another-session:2";
    let mut body = sse::open(&app, STREAM, Some(legacy_cursor), None).await;
    let (cursor, signal) = sse::next_event(&mut body, "server.connected").await;
    assert!(cursor.is_none());
    assert!(!signal["epoch"].as_str().unwrap().is_empty());
    append(&store, 1);
    next_sse(&mut body, 1).await;
}

#[tokio::test]
async fn future_cursor_is_rejected_and_zero_is_valid_for_empty_session() {
    let store = store_with_session();
    let mut state = ServerState::with_storage(store.clone());
    let _bus = sse::mount(&mut state).await;
    let app = router(state);
    assert_eq!(
        get_status(&app, &format!("{EVENTS}?cursor={SESSION}:0")).await,
        StatusCode::OK
    );
    append(&store, 1);
    assert_eq!(
        get_status(&app, &format!("{EVENTS}?cursor={SESSION}:2")).await,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(get_status(&app, SNAPSHOT).await, StatusCode::OK);

    let mut initial = sse::open(&app, STREAM, None, None).await;
    let (_, connected) = sse::next_event(&mut initial, "server.connected").await;
    let future_cursor = format!("evt_{}_200", connected["epoch"].as_str().unwrap());
    drop(initial);
    let mut resumed = sse::open(&app, STREAM, Some(&future_cursor), None).await;
    let (cursor, signal) = sse::next_event(&mut resumed, "server.connected").await;
    assert!(cursor.is_none());
    assert_eq!(signal["epoch"], connected["epoch"]);
    append(&store, 2);
    next_sse(&mut resumed, 2).await;
}

#[tokio::test]
async fn configured_bearer_is_required_for_event_http_and_sse() {
    let mut state = ServerState::with_storage(store_with_session());
    state.auth_token = Some("event-secret".into());
    let _bus = sse::mount(&mut state).await;
    let app = router(state);
    for path in [EVENTS, STREAM, SNAPSHOT, "/api/v1/global/event"] {
        for (bearer, status) in [
            (None, StatusCode::UNAUTHORIZED),
            (Some("Bearer wrong"), StatusCode::UNAUTHORIZED),
            (Some(BEARER), StatusCode::OK),
        ] {
            let mut request = Request::builder().uri(path);
            if let Some(bearer) = bearer {
                request = request.header("authorization", bearer);
            }
            let response = app
                .clone()
                .oneshot(request.body(Body::empty()).unwrap())
                .await
                .unwrap();
            assert_eq!(response.status(), status, "{path}");
            if status == StatusCode::UNAUTHORIZED {
                assert_eq!(response.headers()["www-authenticate"], "Bearer");
            }
        }
    }
}

#[tokio::test]
async fn sequence_gap_requires_recovery_before_events_can_be_read() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("events.sqlite");
    let store = SqliteStore::open(&path).unwrap();
    create_session(&store);
    let mut state = ServerState::with_storage(store.clone());
    let mut bus = sse::mount(&mut state).await;
    let app = router(state);
    let mut body = sse::open(&app, STREAM, None, None).await;
    append(&store, 1);
    next_sse(&mut body, 1).await;
    append(&store, 2);
    next_sse(&mut body, 2).await;
    rusqlite::Connection::open(path)
        .unwrap()
        .execute("UPDATE events SET sequence = 3 WHERE sequence = 2", [])
        .unwrap();

    assert_eq!(get_status(&app, SNAPSHOT).await, StatusCode::CONFLICT);
    assert_eq!(get_status(&app, STREAM).await, StatusCode::CONFLICT);
    for sequence in [1, 2] {
        let path = format!("{EVENTS}?cursor={SESSION}:{sequence}");
        assert_eq!(get_status(&app, &path).await, StatusCode::CONFLICT);
    }

    assert!(timeout(TEST_DEADLINE, body.next()).await.unwrap().is_none());
    drop(body);
    drop(app);
    bus.shutdown().await.unwrap();
    drop(bus);
    drop(store);
    temp.close().unwrap();
}

#[tokio::test]
async fn websocket_replays_missed_facts_while_sse_delivers_matching_live_notifications() {
    let store = store_with_session();
    let mut state = ServerState::with_storage(store.clone());
    state.auth_token = Some("event-secret".into());
    let _bus = sse::mount(&mut state).await;
    let app = router(state);
    let mut initial = sse::open(&app, STREAM, None, Some(BEARER)).await;
    append(&store, 1);
    let (sse_cursor, _) = next_sse(&mut initial, 1).await;
    drop(initial);
    append(&store, 2);

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn({
        let app = app.clone();
        async move { axum::serve(listener, app).await.unwrap() }
    });
    let url = format!("ws://{addr}{EVENTS}/ws");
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
        .insert("authorization", BEARER.parse().unwrap());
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
        .insert("authorization", BEARER.parse().unwrap());
    let (mut socket, upgrade) = timeout(TEST_DEADLINE, connect_async(authenticated))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(upgrade.status(), StatusCode::SWITCHING_PROTOCOLS);

    let replayed = next_ws(&mut socket).await;
    assert_eq!(replayed["sequence"], 2);
    let history = get_json(&app, &format!("{EVENTS}?cursor={SESSION}:1"), Some(BEARER)).await;
    assert_eq!(replayed["event_id"], history["events"][0]["event_id"]);

    let mut body = sse::open(&app, STREAM, Some(&sse_cursor), Some(BEARER)).await;
    sse::next_event(&mut body, "server.connected").await;
    for sequence in [3, 4] {
        append(&store, sequence);
        let frame = next_ws(&mut socket).await;
        let (_, properties) = next_sse(&mut body, sequence).await;
        assert_eq!(frame["event_id"], properties["eventID"]);
        assert_eq!(frame["event_type"], properties["eventType"]);
        assert_eq!(frame["sequence"], properties["sessionSequence"]);
        assert_eq!(frame["payload_json"], properties["payloadJSON"]);
    }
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
