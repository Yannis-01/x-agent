//! HTTP 错误信封的单元测试：400 信封与旧错误模型逐字段对照。期望值来自 old_perf.md §5。

use agent_plugin_http::ApiError;
use axum::{
    body::to_bytes,
    http::StatusCode,
    response::IntoResponse,
};

async fn body_json(response: axum::response::Response) -> serde_json::Value {
    let bytes = to_bytes(response.into_body(), 64 * 1024)
        .await
        .expect("the error body is readable");
    serde_json::from_slice(&bytes).expect("the error body is JSON")
}

/// UT for the manual invalid-request envelope
/// # Brief
/// Build the limit rejection and compare code, error_code, message and details.
#[tokio::test]
async fn ut_invalid_request_envelope_matches_the_legacy_shape() {
    let response = ApiError::invalid_request(
        "config.invalid_request",
        "Validation failed: query field \"limit\" — 0 (expected: a positive integer)",
    )
    .into_response();
    assert_eq!(StatusCode::BAD_REQUEST, response.status());
    let json = body_json(response).await;
    let error = json.get("error").expect("the envelope wraps an error");
    assert_eq!(Some(&serde_json::json!("invalid_request")), error.get("code"));
    assert_eq!(
        Some(&serde_json::json!("config.invalid_request")),
        error.get("error_code")
    );
    assert_eq!(
        Some(&serde_json::json!(
            "Validation failed: query field \"limit\" — 0 (expected: a positive integer)"
        )),
        error.get("message")
    );
    // Core 的 v2 信封在 details 为空时省略该键（全仓一致）；非空时为对象。
    assert!(
        error.get("details").map(|details| details.is_object()).unwrap_or(true),
        "details is an object when present"
    );
}

/// UT for the unauthorized envelope
/// # Brief
/// The bearer-required error carries the 401 status and the auth error code.
#[tokio::test]
async fn ut_bearer_required_envelope_matches_the_legacy_shape() {
    let response = ApiError::bearer_required().into_response();
    assert_eq!(StatusCode::UNAUTHORIZED, response.status());
    let json = body_json(response).await;
    let error = json.get("error").expect("the envelope wraps an error");
    assert_eq!(Some(&serde_json::json!("unauthorized")), error.get("code"));
    assert_eq!(
        Some(&serde_json::json!("auth.invalid_request")),
        error.get("error_code")
    );
}
