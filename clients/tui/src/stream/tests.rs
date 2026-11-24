use super::*;
use axum::{
    Json, Router,
    extract::{Path, Query, Request},
    http::{HeaderMap, StatusCode},
    middleware,
    response::IntoResponse,
    routing::get,
};
use serde_json::json;
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};
use tokio::net::TcpListener;

#[test]
fn retries_transport_interruption_but_stops_on_invalid_event_data() {
    assert!(!permanent(&ClientError::Timeout));
    assert!(!permanent(&ClientError::HttpStatus(503)));
    assert!(!permanent(&ClientError::HttpStatus(429)));
    assert!(permanent(&ClientError::HttpStatus(401)));
    assert!(permanent(&ClientError::Protocol("invalid event sequence")));
    assert!(permanent(&ClientError::ResponseTooLarge));
}

#[tokio::test]
async fn reconnect_authenticates_before_snapshot_and_resubscribes_with_same_cursor() {
    let requests = Arc::new(Mutex::new(Vec::new()));
    let captured = requests.clone();
    let routes = Router::new()
        .route(
            "/api/v1/capabilities",
            get(|| async {
                Json(json!({
                    "protocol_version":"codeagent.v1","transports":["sse"],"features":[]
                }))
            }),
        )
        .route(
            "/api/v1/sessions/reconnect/snapshot",
            get(|| async {
                Json(json!({
                    "session_id":"reconnect","state":"Active","last_sequence":2,"state_version":0
                }))
            }),
        )
        .route(
            "/api/v1/sessions/reconnect/events/stream",
            get(|| async { ([("content-type", "text/event-stream")], "") }),
        )
        .layer(middleware::from_fn(
            move |request: Request, next: middleware::Next| {
                let captured = captured.clone();
                async move {
                    let stale = {
                        let mut recorded = captured.lock().unwrap();
                        let credential = request.headers()["authorization"]
                            .to_str()
                            .unwrap()
                            .to_owned();
                        recorded.push((
                            request.uri().path_and_query().unwrap().as_str().to_owned(),
                            credential.clone(),
                        ));
                        recorded.len() > 3 && credential != "Bearer refreshed"
                    };
                    if stale {
                        return StatusCode::UNAUTHORIZED.into_response();
                    }
                    next.run(request).await
                }
            },
        ));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, routes).await.unwrap() });
    let first = Client::connect(address, Some("old")).await.unwrap();
    let follower = Follower::new(first).unwrap();
    let session = "reconnect".into();
    let initial = follower.open(&session).await.unwrap().unwrap();
    let (send, mut updates) = mpsc::channel(4);
    let watcher = tokio::spawn(follower.follow(
        session,
        initial.subscription,
        send,
        move || async move { Client::connect(address, Some("refreshed")).await },
    ));
    assert!(matches!(updates.recv().await, Some(Update::Retry)));
    let update = tokio::time::timeout(Duration::from_secs(4), updates.recv())
        .await
        .unwrap();
    assert!(matches!(
        update,
        Some(Update::Reconnected {
            reset_projection: false,
            ..
        })
    ));
    watcher.abort();
    server.abort();
    let requests = requests.lock().unwrap();
    assert_eq!(
        requests[3],
        ("/api/v1/capabilities".into(), "Bearer refreshed".into())
    );
    assert_eq!(
        requests[4],
        (
            "/api/v1/sessions/reconnect/snapshot".into(),
            "Bearer refreshed".into()
        )
    );
    assert_eq!(requests[2].0, requests[5].0);
    assert!(requests[5].0.contains("cursor=reconnect%3A2"));
    assert_eq!(requests[5].1, "Bearer refreshed");
}

#[tokio::test]
async fn reconnect_rebases_to_a_valid_error_hint_or_the_independent_snapshot() {
    let routes = Router::new()
        .route("/api/v1/capabilities", get(|| async {
            Json(json!({"protocol_version":"codeagent.v1","transports":["sse"],"features":[]}))
        }))
        .route("/api/v1/sessions/{session}/snapshot", get(|Path(session): Path<String>, headers: HeaderMap| async move {
            let sequence = if headers["authorization"] == "Bearer old" { 10 } else { 1 };
            Json(json!({"session_id":session,"state":"Active","last_sequence":sequence,"state_version":0}))
        }))
        .route("/api/v1/sessions/{session}/events/stream", get(|Path(session): Path<String>, headers: HeaderMap,
            Query(query): Query<HashMap<String, String>>| async move {
            let cursor = &query["cursor"];
            if headers["authorization"] == "Bearer old" {
                assert_eq!(cursor, &format!("{session}:10"));
            } else if cursor == &format!("{session}:10") {
                let hint = if session == "foreign" { "another-session" } else { session.as_str() };
                let mut problem = json!({"code":"conflict","retryable":false,
                    "snapshot":{"session_id":hint,"state":"Active","state_version":0,"last_sequence":4,
                        "snapshot_id":null,"snapshot_json":null,"schema_version":null},
                    "cursor":format!("{hint}:4")});
                if session == "bad-content" {
                    problem["snapshot"]["snapshot_json"] = json!("{\"active_turns\":\"invalid\"}");
                }
                return (StatusCode::CONFLICT, Json(problem)).into_response();
            } else {
                let expected = if session == "valid" { 4 } else { 1 };
                assert_eq!(cursor, &format!("{session}:{expected}"));
            }
            ([("content-type", "text/event-stream")], "").into_response()
        }));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, routes).await.unwrap() });
    for (name, expected) in [("valid", 4), ("foreign", 1), ("bad-content", 1)] {
        let first = Client::connect(address, Some("old")).await.unwrap();
        let follower = Follower::new(first).unwrap();
        let session = SessionId::from(name);
        let initial = follower.open(&session).await.unwrap().unwrap();
        let (send, mut updates) = mpsc::channel(4);
        let watcher = tokio::spawn(follower.follow(
            session,
            initial.subscription,
            send,
            move || async move { Client::connect(address, Some("refreshed")).await },
        ));
        assert!(matches!(updates.recv().await, Some(Update::Retry)));
        let update = tokio::time::timeout(Duration::from_secs(4), updates.recv())
            .await
            .unwrap();
        let Some(Update::Reconnected {
            snapshot,
            reset_projection: true,
            ..
        }) = update
        else {
            panic!("failed to rebase {name}");
        };
        assert_eq!(snapshot.last_sequence, expected);
        watcher.abort();
    }
    server.abort();
}

#[tokio::test]
async fn rebase_replaces_the_terminal_lifecycle_and_cursor_even_after_rollback() {
    let routes = Router::new().route(
        "/api/v1/capabilities",
        get(|| async {
            Json(json!({"protocol_version":"codeagent.v1","transports":["sse"],"features":[]}))
        }),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, routes).await.unwrap() });
    let client = Client::connect(address, Some("read-token")).await.unwrap();
    let archived = serde_json::from_value(json!({"session_id":"s","state":"Archived","state_version":9,
        "last_sequence":10,"snapshot_json":"{\"active_turns\":[{\"turn_id\":\"old\",\"state\":\"Running\",\"state_version\":4}]}"})).unwrap();
    let recovered =
        serde_json::from_value(json!({"session_id":"s","state":"Active","state_version":3,
        "last_sequence":4}))
        .unwrap();
    let mut output = Vec::new();
    let mut screen = crate::screen::Screen::new(SessionId::from("s"), &mut output);
    screen.restore(&client, &archived).await.unwrap();
    assert!(screen.require_open_session().is_err());
    assert_eq!(screen.turn_version("old"), Ok(4));
    screen.restore(&client, &recovered).await.unwrap();
    assert!(screen.require_open_session().is_ok());
    assert!(screen.turn_version("old").is_err());
    let output = String::from_utf8(output).unwrap();
    assert!(output.contains("会话状态 Active (版本 3)。\n"));
    assert!(output.ends_with("持久事件序号 4。\n"));
    server.abort();
}
