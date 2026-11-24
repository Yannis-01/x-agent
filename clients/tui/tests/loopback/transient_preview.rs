//! 用真实 TUI 进程和回环 SSE 验证断线前后的预览生命周期。

use super::*;
use axum::{Json, Router, routing::get};
use serde_json::{Value, json};
use std::sync::atomic::{AtomicUsize, Ordering};

#[tokio::test]
async fn terminal_clears_live_preview_and_accepts_fresh_stream_sequence() {
    let subscriptions = Arc::new(AtomicUsize::new(0));
    let seen = subscriptions.clone();
    let routes = Router::new()
        .route("/api/v1/capabilities", get(|| async {
            Json(json!({"protocol_version":"codeagent.v1","transports":["http","sse"],"features":[]}))
        }))
        .route("/api/v1/sessions/live-session/snapshot", get(|| async {
            Json(json!({"session_id":"live-session","state":"Active","state_version":0,
                "snapshot_id":"live-snapshot","last_sequence":0,"schema_version":"v1",
                "snapshot_json":json!({"active_turns":[{"turn_id":"live-turn","state":"Running","state_version":2}]}).to_string()}))
        }))
        .route("/api/v1/sessions/live-session/events/stream", get(move |request: Request| {
            let first = seen.fetch_add(1, Ordering::SeqCst) == 0;
            async move {
                assert!(request.uri().query().unwrap().contains("cursor=live-session%3A0"));
                let first_token = if first { "断线前草稿" } else { "重连后草稿" };
                let token = event("Token", 1, json!({"text":first_token,"token_index":1,"turn_state_version":2}));
                let body = if first {
                    Body::from(token)
                } else {
                    let tool = event("ToolProgress", 2, json!({"operation":"uppercase","phase":"started"}));
                    Body::from_stream(futures_util::stream::iter([Ok::<_, std::io::Error>(token + &tool)])
                        .chain(futures_util::stream::pending()))
                };
                Response::builder().header("content-type", "text/event-stream").body(body).unwrap()
            }
        }));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let service = tokio::spawn(async move { axum::serve(listener, routes).await.unwrap() });
    let mut terminal = Terminal::start(address, "live-session");
    terminal.read("断线前草稿").await;
    terminal.read("临时预览已清空").await;
    terminal.read("已重新订阅").await;
    terminal.read("重连后草稿").await;
    terminal.read("转为大写 · 执行中").await;
    assert_eq!(subscriptions.load(Ordering::SeqCst), 2);
    terminal.send("/quit");
    let status = tokio::task::spawn_blocking(move || terminal.child.wait().unwrap());
    assert!(
        timeout(Duration::from_secs(5), status)
            .await
            .unwrap()
            .unwrap()
            .success()
    );
    service.abort();
}

fn event(event_type: &str, sequence: i64, payload: Value) -> String {
    let body = json!({"event_id":format!("preview-{sequence}"),"event_type":event_type,
        "event_version":1,"durability":"transient","session_id":"live-session","turn_id":"live-turn",
        "stream_sequence":sequence,"payload":payload,"occurred_at":"2026-11-22T00:00:00Z"});
    format!("event: {event_type}\ndata: {body}\n\n")
}
