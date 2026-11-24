//! 使用真实回环 HTTP 验证维护入口只调用窄接口，并重新读取轮换后的凭据。

use super::*;
use axum::{Json, Router, extract::Request, http::StatusCode, middleware, routing::get};
use serde_json::{Value, json};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicUsize, Ordering},
};
use tokio::net::TcpListener;

#[tokio::test]
async fn only_scoped_requests_are_sent_and_acknowledgement_uses_the_viewed_notice() {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let discovered = seen.clone();
    let calls = Arc::new(AtomicUsize::new(0));
    let attempts = calls.clone();
    let routes = Router::new()
        .route("/api/v1/status", get(|| async { Json(json!({
            "status":"maintenance","active_sessions":0,"storage_fault":"critical_schema_missing",
            "backup_retention_days":30,
            "last_backup_recovery":{"duration_millis":45,"completed_at_unix_seconds":1_700_000_000_u64,
                "reached":"read_only_maintenance"}
        })) }))
        .route("/api/v1/notifications", get(|| async { Json(json!({
            "notifications":[{"notification_id":"notice-current","event_id":"event-current",
                "session_id":null,"turn_id":null,"category":"maintenance","state":"pending",
                "occurred_at":"2026-11-23T00:00:00Z","resource_version":0,"severity":"warning",
                "title":"恢复维护","suggested_action":"检查恢复报告"}],"next_after":null
        })) }))
        .route("/api/v1/notifications/notice-current/acknowledge", axum::routing::post(move |Json(body): Json<Value>| {
            let attempts = attempts.clone();
            async move {
                assert_eq!(body["event_id"], "event-current");
                assert_eq!(body["resource_version"], 0);
                assert_eq!(body["request_id"], body["idempotency_key"]);
                if attempts.fetch_add(1, Ordering::Relaxed) == 0 {
                    return (StatusCode::SERVICE_UNAVAILABLE, Json(body));
                }
                (StatusCode::OK, Json(json!({"notification_id":"notice-current",
                    "event_id":body["event_id"],"resource_version":0,"acknowledged_at":"2026-11-23T00:00:00Z","state":"acknowledged"})))
            }
        }))
        .layer(middleware::from_fn(move |request: Request, next: middleware::Next| {
            let discovered = discovered.clone();
            async move {
                let (parts, body) = request.into_parts();
                let bytes = axum::body::to_bytes(body, 2048).await.unwrap();
                discovered.lock().unwrap().push((parts.method.clone(), parts.uri.path().to_owned(),
                    parts.headers["authorization"].to_str().unwrap().to_owned(), bytes.clone()));
                next.run(Request::from_parts(parts, axum::body::Body::from(bytes))).await
            }
        }));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, routes).await.unwrap() });
    let (sender, mut input) = mpsc::channel(16);
    for line in [
        "旧会话文本",
        "/cancel cached-turn",
        "/resume cached-turn",
        "/approval yes",
        "/message cached-message",
        "/notification-read notice-current",
        "/notifications next",
        "/notifications",
        "/notification-read cached-notice",
        "/notification-read notice-current",
        "/notification-read notice-current",
        "/quit",
    ] {
        sender.send(Ok(line.into())).await.unwrap();
    }
    let reads = AtomicUsize::new(0);
    let mut output = Vec::new();
    interact(&mut input, &mut output, || async {
        let index = reads.fetch_add(1, Ordering::Relaxed);
        Ok(MaintenanceClient::connect(
            address,
            &format!("fixture-{index}"),
        )?)
    })
    .await
    .unwrap();
    server.abort();

    let output = String::from_utf8(output).unwrap();
    assert!(output.contains(STORAGE_FAULT_NOTICE));
    assert!(output.contains("最近一次恢复到只读维护耗时 45 毫秒"));
    assert!(!output.contains("自动备份保留"));
    assert!(output.contains("恢复维护"));
    assert!(output.contains("维护告警已确认已读"));
    assert!(output.contains("请先使用 /notifications 查看当前维护告警"));
    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 4);
    assert_eq!(seen[0].1, "/api/v1/status");
    assert_eq!(seen[1].1, "/api/v1/notifications");
    assert_eq!(
        seen[2].1,
        "/api/v1/notifications/notice-current/acknowledge"
    );
    assert_eq!(seen[2].1, seen[3].1);
    assert_eq!(seen[2].3, seen[3].3);
    assert_eq!(seen[2].2, "Bearer fixture-2");
    assert_eq!(seen[3].2, "Bearer fixture-3");
}
