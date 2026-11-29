use agent_plugin_http::{ApiError, ApiErrorCode};
use axum::{body::to_bytes, http::StatusCode, response::IntoResponse};
use serde_json::{Value, json};

#[test]
fn validates_known_statuses_and_accepts_unlisted_statuses() {
    assert!(
        ApiError::new(
            StatusCode::NOT_FOUND,
            ApiErrorCode::NoCurrentGoal,
            "Missing"
        )
        .is_ok()
    );
    assert!(ApiError::new(StatusCode::NOT_FOUND, ApiErrorCode::Unauthorized, "Missing").is_err());
    assert!(
        ApiError::new(
            StatusCode::BAD_GATEWAY,
            ApiErrorCode::TokenExchangeError,
            "Failed"
        )
        .is_ok()
    );
}

#[tokio::test]
async fn encodes_default_reasons_and_filters_response_header_details() {
    assert_eq!(
        ApiErrorCode::ResourceGone.default_error_code("/api/v1/session/abc"),
        "resource.not_found"
    );
    assert_eq!(
        ApiErrorCode::NotFound.default_error_code("/api/v2/workspaces"),
        "workspace.not_found"
    );
    assert_eq!(
        ApiErrorCode::InvalidRequest.default_error_code("/api/v1/custom?directory=foo"),
        "custom.invalid_request"
    );
    assert_eq!(
        ApiErrorCode::InvalidRequest.default_error_code("/api/v3/config"),
        "server.error"
    );

    let Value::Object(details) = json!({
        "response_headers": {
            "Vary": "Origin",
            "Access-Control-Allow-Origin": "https://example.com",
            "Authorization": "secret",
            "Access-Control-Unknown": "ignored"
        },
        "scope": "sessions:read"
    }) else {
        unreachable!()
    };
    let response = ApiError::new(
        StatusCode::UNAUTHORIZED,
        ApiErrorCode::Unauthorized,
        "Missing",
    )
    .unwrap()
    .with_request_path("/api/v2/auth/status")
    .with_details(details)
    .into_response();
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(
        response.headers()["content-type"],
        "application/json; charset=utf-8"
    );
    assert!(!response.headers().contains_key("www-authenticate"));
    let bytes = to_bytes(response.into_body(), 4096).await.unwrap();
    assert_eq!(
        serde_json::from_slice::<Value>(&bytes).unwrap(),
        json!({"error": {
            "code": "unauthorized",
            "error_code": "auth.unauthorized",
            "message": "Missing",
            "details": {
                "response_headers": {
                    "Vary": "Origin",
                    "Access-Control-Allow-Origin": "https://example.com"
                },
                "scope": "sessions:read"
            }
        }})
    );
}

#[test]
fn explicit_reason_takes_priority_in_either_call_order() {
    let path = "/api/v2/workspaces/missing";
    let explicit_first =
        ApiError::not_found("webhook.record_not_found", "Missing").with_request_path(path);
    let explicit_last = ApiError::new(StatusCode::NOT_FOUND, ApiErrorCode::NotFound, "Missing")
        .unwrap()
        .with_request_path(path)
        .with_error_code("webhook.record_not_found");

    for error in [explicit_first, explicit_last] {
        let body = serde_json::to_value(error).unwrap();
        assert_eq!(body["error_code"], "webhook.record_not_found");
    }
}
