//! `/status` 使用当前授权快照的截止时间，重连后遗留旧值必须消失。

use super::*;
use axum::{Json, Router, body::Bytes, http::HeaderMap, routing::get};
use serde_json::json;
use std::{
    io,
    sync::atomic::{AtomicUsize, Ordering},
};
use tokio::sync::Notify;

#[tokio::test]
async fn terminal_status_uses_utc_deadline_and_clears_it_after_reconnecting_to_a_legacy_service() {
    let snapshots = Arc::new(AtomicUsize::new(0));
    let captured_snapshots = snapshots.clone();
    let streams = Arc::new(AtomicUsize::new(0));
    let disconnect = Arc::new(Notify::new());
    let drop_first_stream = disconnect.clone();
    let routes = Router::new()
        .route("/api/v1/capabilities", get(|| async { Json(json!({
            "protocol_version":"codeagent.v1","transports":["sse"],"features":[]
        })) }))
        .route("/api/v1/status", get(|| async { Json(json!({"status":"ready","active_sessions":1})) }))
        .route("/api/v1/sessions/retention/snapshot", get(move |headers: HeaderMap| {
            assert_eq!(headers["authorization"], "Bearer terminal-token");
            let first = captured_snapshots.fetch_add(1, Ordering::SeqCst) == 0;
            async move {
                let mut snapshot = json!({"session_id":"retention","state":"Active","state_version":0,"last_sequence":0});
                if first {
                    snapshot["retention_until_unix_seconds"] = json!(1_806_537_600);
                }
                Json(snapshot)
            }
        }))
        .route("/api/v1/sessions/retention/events/stream", get(move || {
            let first = streams.fetch_add(1, Ordering::SeqCst) == 0;
            let disconnect = drop_first_stream.clone();
            async move {
                let open = futures_util::stream::iter([Ok::<_, io::Error>(Bytes::from_static(b": open\n\n"))]);
                let later = futures_util::stream::once(async move {
                    if first {
                        disconnect.notified().await;
                    } else {
                        std::future::pending::<()>().await;
                    }
                    Ok(Bytes::from_static(b": closed\n\n"))
                });
                Response::builder().header("content-type", "text/event-stream")
                    .body(Body::from_stream(open.chain(later))).unwrap()
            }
        }));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let service = tokio::spawn(async move { axum::serve(listener, routes).await.unwrap() });
    let mut terminal = Terminal::start(address, "retention");
    terminal.read("已订阅").await;
    terminal.send("/status");
    terminal.read("会话保留截止时间 2027-04-01T00:00:00Z").await;
    disconnect.notify_one();
    terminal.read("已重新订阅").await;
    terminal.send("/status");
    terminal.read("会话保留截止时间未知").await;
    assert_eq!(snapshots.load(Ordering::SeqCst), 2);
    service.abort();
}
