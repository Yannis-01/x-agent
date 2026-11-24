//! 全局通知通过普通 CLI 凭据读取和确认，无需创建或选择 Session。

use axum::{
    Json, Router,
    http::HeaderMap,
    routing::{get, post},
};
use serde_json::{Value, json};
use std::{
    net::SocketAddr,
    process::{Command, Output},
};
use tokio::net::TcpListener;

const TOKEN: &str = "local-notification-cli-fixture";

#[tokio::test]
async fn global_deletion_notification_is_accessible_without_a_session() {
    let routes = Router::new()
        .route("/api/v1/capabilities", get(|| async { Json(json!({
            "protocol_version":"codeagent.v1","transports":["http"],"features":["notification_inbox"]
        })) }))
        .route("/api/v1/notifications", get(|headers: HeaderMap| async move {
            authorize(&headers);
            Json(json!({"notifications":[{
                "notification_id":"notice-delete","event_id":"event-delete","session_id":null,
                "turn_id":null,"category":"session_deleted","state":"pending","occurred_at":"2026-11-23T00:00:00Z",
                "resource_version":3,"severity":"warning","title":"会话已删除","suggested_action":"核对删除结果"
            }], "next_after":null}))
        }))
        .route("/api/v1/notifications/notice-delete/acknowledge", post(|headers: HeaderMap, Json(input): Json<Value>| async move {
            authorize(&headers);
            assert_eq!(input, json!({"event_id":"event-delete","resource_version":3,
                "request_id":"r","idempotency_key":"k"}));
            Json(json!({"notification_id":"notice-delete","event_id":"event-delete","resource_version":3,
                "state":"acknowledged","acknowledged_at":"2026-11-23T00:00:01Z"}))
        }));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        axum::serve(listener, routes).await.unwrap();
    });
    let first = run(address, &["notification", "list"]).await;
    let listed = json_output(first);
    assert_eq!(listed["notifications"][0]["category"], "session_deleted");
    assert!(listed["notifications"][0]["session_id"].is_null());
    let request = &[
        "notification",
        "acknowledge",
        "notice-delete",
        "event-delete",
        "r",
        "k",
        "3",
    ];
    let receipt = json_output(run(address, request).await);
    assert_eq!(receipt["state"], "acknowledged");
    assert_eq!(json_output(run(address, request).await), receipt);
    server.abort();
}

fn authorize(headers: &HeaderMap) {
    assert_eq!(headers["authorization"], format!("Bearer {TOKEN}"));
}

fn json_output(output: Output) -> Value {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap()
}

async fn run(address: SocketAddr, args: &'static [&'static str]) -> Output {
    tokio::task::spawn_blocking(move || {
        Command::new(env!("CARGO_BIN_EXE_codeagent-client"))
            .args(args)
            .env("CODEAGENT_ADDRESS", address.to_string())
            .env("CODEAGENT_BEARER_TOKEN", TOKEN)
            .output()
            .unwrap()
    })
    .await
    .unwrap()
}
