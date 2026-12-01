use super::*;
use axum::{
    extract::Path,
    http::{HeaderMap, StatusCode},
};

#[tokio::test]
async fn credential_commands_use_fixed_paths_and_require_empty_success_receipts() {
    let (address, task) = listen(
        Router::new()
            .route(
                "/api/v1/auth/logout",
                post(
                    |headers: HeaderMap, Json(body): Json<serde_json::Value>| async move {
                        assert_eq!(headers["authorization"], "Bearer local-device");
                        assert_eq!(body, json!({}));
                        StatusCode::NO_CONTENT
                    },
                ),
            )
            .route(
                "/api/v1/auth/devices/{device}/revoke",
                post(
                    |Path(device): Path<String>, Json(body): Json<serde_json::Value>| async move {
                        assert_eq!(body, json!({"confirm": true}));
                        if device == "device/sys:42" {
                            StatusCode::NO_CONTENT
                        } else {
                            StatusCode::OK
                        }
                    },
                ),
            ),
    )
    .await;
    let client = Client::connect(address, Some("local-device"))
        .await
        .unwrap();
    client.logout().await.unwrap();
    client.revoke_device("device/sys:42").await.unwrap();
    assert!(matches!(
        client.revoke_device("unexpected").await,
        Err(ClientError::HttpStatus(200))
    ));
    assert!(matches!(
        client.revoke_device(" .. ").await,
        Err(ClientError::Protocol(_))
    ));
    task.abort();
}
