use axum::{
    Router,
    extract::State,
    http::{HeaderMap, StatusCode},
    response::IntoResponse,
    routing::get,
};
use codeagent_sdk::{ClientOptions, SdkError, SseOptions, SseProgress};
use futures_util::StreamExt;
use std::{
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

async fn client(app: Router) -> (codeagent_sdk::FetchClient, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let options = ClientOptions::new(
        format!("http://{}", listener.local_addr().unwrap()),
        "fixture",
        "key",
    );
    let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (
        codeagent_sdk::v2::create_code_agent_client_fetch(options)
            .await
            .unwrap(),
        task,
    )
}

fn options(progress: &SseProgress) -> SseOptions {
    SseOptions {
        progress: Some(progress.clone()),
        initial_retry: Duration::from_millis(1),
        max_retries: Some(1),
        ..Default::default()
    }
}

#[tokio::test]
async fn fixed_server_frames_are_consumed_without_negotiation_or_a_cursor() {
    let app = Router::new().route("/api/v2/event", get(|headers: HeaderMap| async move {
        assert!(!headers.contains_key("x-codeagent-sse-protocol"));
        ([("content-type", "text/event-stream")], "event: server.connected\ndata: {\"epoch\":\"run\"}\n\nevent: message.part.delta\ndata: {\"id\":\"fact:1\",\"type\":\"message.part.delta\",\"properties\":{\"text\":\"hello\",\"extra\":[1,2]}}\n\n")
    }));
    let (client, task) = client(app).await;
    let progress = SseProgress::default();
    let mut stream = client
        .sse_frames("/event", None, options(&progress))
        .await
        .unwrap();
    let connected = stream.next().await.unwrap().unwrap();
    assert_eq!(connected.event, "server.connected");
    assert!(connected.cursor.is_none());
    connected.acknowledge().unwrap();
    let frame = stream.next().await.unwrap().unwrap();
    assert_eq!(frame.event, "message.part.delta");
    assert!(frame.cursor.is_none());
    frame.acknowledge().unwrap();
    let value = match frame.data {
        codeagent_sdk::EventData::Known(value) | codeagent_sdk::EventData::Json(value) => value,
        other => panic!("expected JSON business event, got {other:?}"),
    };
    assert_eq!(value["properties"]["text"], "hello");
    assert_eq!(value["properties"]["extra"], serde_json::json!([1, 2]));
    assert!(progress.applied_cursor().is_none());
    task.abort();
}

#[tokio::test]
async fn applied_cursor_advances_only_after_contiguous_application_acknowledgements() {
    let app = Router::new().route("/api/v2/event", get(|| async {
        ([("content-type", "text/event-stream")], "event: server.connected\ndata: {\"cursor\":\"view.0\"}\n\nid: view.1\ndata: {\"id\":\"event-1\"}\n\nid: view.2\ndata: {\"id\":\"event-2\"}\n\n")
    }));
    let (client, task) = client(app).await;
    let progress = SseProgress::default();
    let mut stream = client
        .sse_frames("/event", None, options(&progress))
        .await
        .unwrap();
    let connected = stream.next().await.unwrap().unwrap();
    assert!(progress.applied_cursor().is_none());
    connected.acknowledge().unwrap();
    let first = stream.next().await.unwrap().unwrap();
    let second = stream.next().await.unwrap().unwrap();
    second.acknowledge().unwrap();
    assert_eq!(progress.applied_cursor().as_deref(), Some("view.0"));
    first.acknowledge().unwrap();
    assert_eq!(progress.applied_cursor().as_deref(), Some("view.2"));
    drop(stream);
    assert_eq!(progress.applied_cursor().as_deref(), Some("view.2"));
    task.abort();
}

#[tokio::test]
async fn reconnect_replays_an_unapplied_frame_and_never_uses_the_received_cursor() {
    let calls = Arc::new(AtomicUsize::new(0));
    let app = Router::new().route("/api/v2/event", get(|State(calls): State<Arc<AtomicUsize>>, headers: HeaderMap| async move {
        let call = calls.fetch_add(1, Ordering::Relaxed);
        assert!(!headers.contains_key("x-codeagent-sse-protocol"));
        if call == 0 { assert!(!headers.contains_key("last-event-id")); }
        else { assert_eq!(headers["last-event-id"], "view.0"); }
        ([("content-type", "text/event-stream")], "event: server.connected\ndata: {\"cursor\":\"view.0\"}\n\nid: view.1\ndata: {\"id\":\"event-1\"}\n\n")
    })).with_state(calls.clone());
    let (client, task) = client(app).await;
    let progress = SseProgress::default();
    let mut stream = client
        .sse_frames("/event", None, options(&progress))
        .await
        .unwrap();
    stream.next().await.unwrap().unwrap().acknowledge().unwrap();
    let unapplied = stream.next().await.unwrap().unwrap();
    let connected = stream.next().await.unwrap().unwrap();
    assert_eq!(connected.event, "server.connected");
    connected.acknowledge().unwrap();
    let replayed = stream.next().await.unwrap().unwrap();
    assert_eq!(unapplied.cursor, replayed.cursor);
    assert!(unapplied.acknowledge().is_err());
    replayed.acknowledge().unwrap();
    assert_eq!(progress.applied_cursor().as_deref(), Some("view.1"));
    assert_eq!(calls.load(Ordering::Relaxed), 2);
    task.abort();
}

#[tokio::test]
async fn expired_and_mismatched_cursors_and_stream_reset_are_terminal() {
    let calls = Arc::new(AtomicUsize::new(0));
    let app = Router::new()
        .route(
            "/api/v2/mismatch",
            get(|State(calls): State<Arc<AtomicUsize>>| async move {
                calls.fetch_add(1, Ordering::Relaxed);
                (
                    StatusCode::CONFLICT,
                    axum::Json(serde_json::json!({"code": "event_cursor_mismatch"})),
                )
                    .into_response()
            }),
        )
        .route(
            "/api/v2/expired",
            get(|State(calls): State<Arc<AtomicUsize>>| async move {
                calls.fetch_add(1, Ordering::Relaxed);
                (
                    StatusCode::CONFLICT,
                    axum::Json(serde_json::json!({"code": "event_history_expired"})),
                )
                    .into_response()
            }),
        )
        .route(
            "/api/v2/reset",
            get(|| async {
                (
                    [("content-type", "text/event-stream")],
                    "event: server.stream_reset\ndata: {\"reason\":\"event_history_expired\"}\n\n",
                )
            }),
        )
        .with_state(calls.clone());
    let (client, task) = client(app).await;
    let mut stream = client
        .sse_frames("/mismatch", None, SseOptions::default())
        .await
        .unwrap();
    assert!(matches!(
        stream.next().await,
        Some(Err(SdkError::SseCursorMismatch))
    ));
    assert!(stream.next().await.is_none());
    assert_eq!(calls.load(Ordering::Relaxed), 1);
    let mut stream = client
        .sse_frames("/expired", None, SseOptions::default())
        .await
        .unwrap();
    assert!(matches!(
        stream.next().await,
        Some(Err(SdkError::SseCursorExpired))
    ));
    assert!(stream.next().await.is_none());
    assert_eq!(calls.load(Ordering::Relaxed), 2);
    assert!(
        SdkError::SseCursorExpired
            .to_string()
            .contains("reload business state")
    );
    let mut stream = client
        .sse_frames("/reset", None, SseOptions::default())
        .await
        .unwrap();
    assert!(
        matches!(stream.next().await, Some(Err(SdkError::SseStreamReset(reason))) if reason == "event_history_expired")
    );
    assert!(stream.next().await.is_none());
    task.abort();
}
