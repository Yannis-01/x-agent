//! 校验手动备份确认与服务端地址、请求身份和回执的绑定。

use super::listen;
use agent_client_sdk::{BackupCommand, Client, ClientError};
use axum::{Json, Router, routing::post};
use serde_json::{Value, json};

const SECRET: &str = "09abcdef09abcdef09abcdef09abcdef09abcdef09abcdef09abcdef09abcdef";

#[tokio::test]
async fn confirmation_refuses_another_service_and_a_receipt_for_another_command() {
    let route = post(|Json(body): Json<Value>| async move {
        assert_eq!(body["request_id"], "request");
        assert_eq!(body["idempotency_key"], "key");
        if let Some(token) = body.get("confirmation_token") {
            assert_eq!(token, SECRET);
            return Json(json!({
                "state": "completed",
                "backup_id": format!("manual-{}", "0".repeat(64)),
                "completed_at_unix_seconds": 1,
                "file_size_bytes": 12,
                "sha256": "0".repeat(64),
            }));
        }
        Json(json!({
            "state": "confirmation_required",
            "confirmation_token": SECRET,
            "expires_in_seconds": 60,
        }))
    });
    let (address, task) = listen(Router::new().route("/api/v1/backups", route)).await;
    let (other, other_task) = listen(Router::new()).await;
    let client = Client::connect(address, None).await.unwrap();
    let other = Client::connect(other, None).await.unwrap();
    let confirmation = client
        .prepare_backup(&BackupCommand {
            request_id: "request".into(),
            idempotency_key: "key".into(),
        })
        .await
        .unwrap();
    assert!(!format!("{confirmation:?}").contains(SECRET));
    assert!(matches!(
        other.confirm_backup(&confirmation).await,
        Err(ClientError::Protocol(_))
    ));
    assert!(matches!(
        client.confirm_backup(&confirmation).await,
        Err(ClientError::Protocol(_))
    ));
    task.abort();
    other_task.abort();
}
