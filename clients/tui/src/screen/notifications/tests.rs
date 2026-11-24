//! 实时通知能播报新事件，只有显式查看才允许确认该资源版本。

use super::*;
use axum::{
    Json, Router,
    http::StatusCode,
    routing::{get, post},
};
use serde_json::{Value, json};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicI64, Ordering},
};
use tokio::net::TcpListener;

fn page(version: i64) -> Value {
    json!({"notifications": [{"notification_id":"notice-1", "event_id":"event-1",
        "session_id":"session-1", "turn_id":null, "category":"approval", "state":"pending",
        "occurred_at":"2026-11-23T00:00:00Z", "resource_version":version,
        "severity":"high", "title":"等待审批", "suggested_action":"查看审批"}], "next_after":null})
}

#[test]
fn opening_in_maintenance_announces_the_first_read_only_status_once() {
    let mut screen = Screen::new("session-1".into(), Vec::new());
    for _ in 0..2 {
        screen
            .observe_service_status(ServiceStatus {
                status: "maintenance".into(),
                active_sessions: 0,
                storage_fault: None,
                last_successful_full_backup_unix_seconds: None,
                can_stop: false,
                can_logout: None,
                can_create_backup: false,
                backup_retention_days: None,
                last_backup_recovery: None,
                desktop_notification_delivery: None,
                observations: None,
            })
            .unwrap();
    }
    let output = String::from_utf8(screen.output).unwrap();
    assert_eq!(output.matches("服务处于维护状态").count(), 1);
}

#[test]
fn live_service_status_announces_only_a_transition() {
    let mut screen = Screen::new("session-1".into(), Vec::new());
    for status in ["ready", "ready", "maintenance", "maintenance"] {
        screen
            .observe_service_status(ServiceStatus {
                status: status.into(),
                active_sessions: 1,
                storage_fault: None,
                last_successful_full_backup_unix_seconds: None,
                can_stop: false,
                can_logout: None,
                can_create_backup: false,
                backup_retention_days: None,
                last_backup_recovery: None,
                desktop_notification_delivery: None,
                observations: None,
            })
            .unwrap();
    }
    assert_eq!(
        String::from_utf8(screen.output).unwrap(),
        "服务状态已更新为 maintenance。\n"
    );
}

#[tokio::test]
async fn live_poll_deduplicates_without_replacing_the_viewed_pin() {
    let version = Arc::new(AtomicI64::new(1));
    let reads = version.clone();
    let calls = Arc::new(Mutex::new(Vec::new()));
    let writes = calls.clone();
    let routes = Router::new()
        .route("/api/v1/capabilities", get(|| async { Json(json!({"protocol_version":"codeagent.v1",
            "transports":["http"],"features":["notification_inbox"]})) }))
        .route("/api/v1/notifications", get(move || { let reads = reads.clone();
            async move { Json(page(reads.load(Ordering::SeqCst))) } }))
        .route("/api/v1/notifications/notice-1/acknowledge", post(move |Json(input): Json<Value>| {
            let writes = writes.clone();
            async move {
                let mut calls = writes.lock().unwrap();
                calls.push(input);
                match calls.len() {
                    1 => (StatusCode::CONFLICT, Json(json!({"code":"conflict"}))),
                    2 => (StatusCode::SERVICE_UNAVAILABLE, Json(json!({"code":"unavailable","retryable":true}))),
                    _ => (StatusCode::ACCEPTED, Json(json!({"notification_id":"notice-1", "event_id":"event-1",
                        "resource_version":2, "acknowledged_at":"2026-11-23T00:00:01Z", "state":"acknowledged"}))),
                }
            }
        }));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        axum::serve(listener, routes).await.unwrap();
    });
    let client = Client::connect(address, Some("fixture-owner"))
        .await
        .unwrap();
    let mut screen = Screen::new("session-1".into(), Vec::new());
    assert!(screen.read_notification(&client, "notice-1").await.is_err());
    screen.show_notifications(&client, false).await.unwrap();
    version.store(2, Ordering::SeqCst);
    for _ in 0..2 {
        screen
            .observe_notifications(client.list_notifications(None, 50).await.unwrap())
            .unwrap();
    }
    assert!(screen.read_notification(&client, "notice-1").await.is_err());
    assert!(screen.read_notification(&client, "notice-1").await.is_err());
    screen.show_notifications(&client, false).await.unwrap();
    assert!(screen.read_notification(&client, "notice-1").await.is_err());
    screen.read_notification(&client, "notice-1").await.unwrap();
    let calls = calls.lock().unwrap();
    assert_eq!(calls.len(), 3);
    assert_eq!(calls[0]["resource_version"], 1);
    assert_eq!(calls[1]["resource_version"], 2);
    assert_eq!(calls[1], calls[2]);
    assert_eq!(
        String::from_utf8(screen.output)
            .unwrap()
            .matches("新通知")
            .count(),
        1
    );
    server.abort();
}
