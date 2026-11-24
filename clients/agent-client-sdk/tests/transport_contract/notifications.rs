//! SDK 校验通知续页和确认回执的身份、顺序与资源版本。

use super::*;
use agent_client_sdk::{MaintenanceClient, NotificationAcknowledgement};
use axum::extract::{Path, Query};
use std::collections::HashMap;

#[tokio::test]
async fn validates_notice_pages_and_acknowledgement_receipts() {
    let routes = Router::new()
        .route(
            "/api/v1/notifications",
            get(|Query(query): Query<HashMap<String, String>>| async move {
                let after = query.get("after").map(String::as_str);
                let (id, next) = match after {
                    None => ("notice/甲", Some("notice/甲")),
                    Some("notice/甲") => ("notice/龟", None),
                    Some(stale) => (stale, None),
                };
                Json(json!({"notifications":[{
                    "notification_id":id,"event_id":"event","session_id":"s",
                    "turn_id":"t","category":"turn_failure","state":"pending",
                    "occurred_at":"2026-11-23T00:00:00Z","resource_version":3,
                    "severity":"error","title":"Turn failed","suggested_action":"Review"
                }],"next_after":next}))
            }),
        )
        .route(
            "/api/v1/notifications/{id}/acknowledge",
            post(
                |Path(id): Path<String>, Json(body): Json<serde_json::Value>| async move {
                    assert_eq!(body["event_id"], "event");
                    let version = if id == "notice/甲" { 3 } else { 4 };
                    Json(
                        json!({"notification_id":id,"event_id":"event","resource_version":version,
                    "acknowledged_at":"2026-11-23T00:00:00Z","state":"acknowledged"}),
                    )
                },
            ),
        );
    let (address, task) = listen(routes).await;
    let client = Client::connect(address, None).await.unwrap();
    let first = client.list_notifications(None, 1).await.unwrap();
    let last = client
        .list_notifications(first.next_after.as_deref(), 1)
        .await
        .unwrap();
    assert!(last.next_after.is_none());
    assert!(matches!(
        client.list_notifications(Some("stale"), 1).await,
        Err(ClientError::Protocol(_))
    ));
    let command = NotificationAcknowledgement {
        event_id: first.notifications[0].event_id.clone(),
        resource_version: 3,
        request_id: "req".into(),
        idempotency_key: "key".into(),
    };
    assert_eq!(
        client
            .acknowledge_notification(&first.notifications[0].notification_id, &command)
            .await
            .unwrap()
            .state,
        "acknowledged"
    );
    assert!(matches!(
        client
            .acknowledge_notification(&last.notifications[0].notification_id, &command)
            .await,
        Err(ClientError::Protocol(_))
    ));
    task.abort();
}

#[tokio::test]
async fn maintenance_sdk_uses_only_scoped_routes() {
    let routes = Router::new()
        .route(
            "/api/v1/status",
            get(|| async {
                Json(json!({"status":"maintenance","active_sessions":0,"can_stop":false}))
            }),
        )
        .route(
            "/api/v1/notifications",
            get(|| async { Json(json!({"notifications":[],"next_after":null})) }),
        );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let task = tokio::spawn(async move {
        axum::serve(listener, routes).await.unwrap();
    });
    let client = MaintenanceClient::connect(address, "scoped-credential").unwrap();
    assert_eq!(client.service_status().await.unwrap().status, "maintenance");
    assert!(
        client
            .list_notifications(None, 50)
            .await
            .unwrap()
            .notifications
            .is_empty()
    );
    task.abort();
}
