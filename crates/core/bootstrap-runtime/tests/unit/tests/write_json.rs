//! 写入协议只接受显式声明的 JSON 字段。

use super::*;
use serde_json::json;

#[tokio::test]
async fn invalid_write_bodies_use_api_error_without_echoing_input() {
    let app = router(ServerState::default());
    let cases = [
        (
            "/api/v1/sessions",
            json!({"session_id": "s", "secret_field": true}),
        ),
        (
            "/api/v1/sessions/s/turns",
            json!({"request_id":"r","idempotency_key":"i","input":"text","secret_field":true}),
        ),
        (
            "/api/v1/turns/t/cancel",
            json!({"request_id":"r","idempotency_key":"i","reason":"stop","state_version":1,"secret_field":true}),
        ),
        (
            "/api/v1/turns/t/resume",
            json!({"request_id":"r","idempotency_key":"i","state_version":1,"secret_field":true}),
        ),
        (
            "/api/v1/sessions/s/branches",
            json!({"branch_id":"b","secret_field":true}),
        ),
    ];
    for (path, payload) in cases {
        let response = app
            .clone()
            .oneshot(
                Request::post(path)
                    .header("content-type", "application/json")
                    .body(Body::from(payload.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST, "{path}");
        let bytes = to_bytes(response.into_body(), 4096).await.unwrap();
        let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(body["error"]["error_code"], "validation");
        assert_eq!(body["error"]["code"], "invalid_request");
        assert!(!String::from_utf8_lossy(&bytes).contains("secret_field"));
    }
}
