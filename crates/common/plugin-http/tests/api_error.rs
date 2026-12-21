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
    assert_eq!(response.headers()["www-authenticate"], "Bearer");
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

#[test]
fn readers_expose_the_status_and_the_derived_reason() {
    let error = ApiError::new(
        StatusCode::CONFLICT,
        ApiErrorCode::PendingGoalReplacement,
        "Missing",
    )
    .unwrap()
    .with_request_path("/api/v2/session/{session_id}/goal");
    assert_eq!(error.status_code(), StatusCode::CONFLICT);
    assert_eq!(error.reason(), "session.pending_goal_replacement");

    // 请求路径给出之前，理由是辅助库的缺省值。
    let error = ApiError::new(
        StatusCode::CONFLICT,
        ApiErrorCode::PendingGoalReplacement,
        "Missing",
    )
    .unwrap();
    assert_eq!(error.reason(), "server.error");

    // 显式设置的理由优先于按路径生成的理由。
    let error = ApiError::new(StatusCode::NOT_FOUND, ApiErrorCode::NotFound, "Missing")
        .unwrap()
        .with_request_path("/api/v2/workspaces/missing")
        .with_error_code("webhook.record_not_found");
    assert_eq!(error.reason(), "webhook.record_not_found");
}

#[test]
fn goal_categories_derive_session_scoped_reasons() {
    // 路径的域名部分是 `session`，所以每个类别都生成 `session.<类别名>`，`ServerError` 也一样：
    // 它不在 `default_error_code` 的固定别名里，按路径生成。只有路径不带域名时才是 `server.error`。
    let path = "/api/v2/session/{session_id}/goal";
    for code in [
        ApiErrorCode::NoCurrentGoal,
        ApiErrorCode::PendingGoalReplacement,
        ApiErrorCode::NoPendingReplacement,
        ApiErrorCode::OnlyActiveCanPause,
        ApiErrorCode::OnlyPausedCanResume,
        ApiErrorCode::InvalidRequest,
        ApiErrorCode::Conflict,
        ApiErrorCode::ServiceUnavailable,
        ApiErrorCode::ServerError,
    ] {
        assert_eq!(
            code.default_error_code(path),
            format!("session.{}", code.as_str()),
            "{code:?}"
        );
    }
    assert_eq!(
        ApiErrorCode::ServerError.default_error_code(""),
        "server.error"
    );
}

#[tokio::test]
async fn business_validation_preserves_the_domain_code_and_public_options() {
    let response = ApiError::validation_error(
        "session.invalid_request",
        "permission_mode",
        "Invalid option",
        &["default", "plan", "bypassPermissions"],
    )
    .into_response();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let bytes = to_bytes(response.into_body(), 4096).await.unwrap();
    let value: Value = serde_json::from_slice(&bytes).unwrap();
    let error = &value["error"];
    assert_eq!(error["error_code"], "session.invalid_request");
    assert_eq!(
        error["message"],
        "Invalid option: expected one of default|plan|bypassPermissions"
    );
    assert_eq!(
        error["details"],
        json!({"validation_errors":[{
            "path":["permission_mode"], "message":"Invalid option",
            "expected":["default","plan","bypassPermissions"]
        }]})
    );
    let empty = ApiError::validation_error(
        "session.invalid_request",
        "question",
        "Cannot be empty",
        &[],
    );
    assert_eq!(
        json!(empty)["details"],
        json!({"validation_errors":[{
            "path":["question"],"message":"Cannot be empty"
        }]})
    );
}

#[tokio::test]
async fn bearer_required_returns_sdk_auth_error_and_challenge() {
    let response = ApiError::bearer_required().into_response();
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(response.headers()["www-authenticate"], "Bearer");
    let bytes = to_bytes(response.into_body(), 4096).await.unwrap();
    assert_eq!(
        serde_json::from_slice::<Value>(&bytes).unwrap(),
        json!({
            "error": {
                "code": "unauthorized",
                "error_code": "auth.invalid_request",
                "message": "Missing authentication token"
            }
        })
    );
}

#[tokio::test]
async fn service_failures_keep_their_reason_and_retry_metadata() {
    let mut failure =
        core_wire::ErrorResponse::new("rate_limited", "Try again", true).with_request_id("req-1");
    failure.retry_after = Some(7);
    failure.details.insert("cause".into(), "quota".into());
    let response = ApiError::from(failure).into_response();
    assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
    let body = to_bytes(response.into_body(), 4096).await.unwrap();
    assert_eq!(
        serde_json::from_slice::<Value>(&body).unwrap(),
        json!({
            "error": {
                "code": "runtime_capacity_exceeded",
                "error_code": "rate_limited",
                "message": "Try again",
                "details": {"cause": "quota", "request_id": "req-1", "retryable": true, "retry_after": 7}
            }
        })
    );
}

#[tokio::test]
async fn service_errors_keep_status_and_distinguish_categories_from_reasons() {
    for (status, reason, category, expected_reason) in [
        (
            401,
            "permission_denied",
            "unauthorized",
            "auth.invalid_request",
        ),
        (403, "permission_denied", "forbidden", "permission_denied"),
        (404, "question.not_found", "not_found", "question.not_found"),
        (409, "conflict", "conflict", "conflict"),
        (413, "validation", "invalid_request", "validation"),
        (503, "unavailable", "service_unavailable", "unavailable"),
    ] {
        let response =
            ApiError::from_status(StatusCode::from_u16(status).unwrap(), reason, "failure")
                .into_response();
        assert_eq!(response.status(), status);
        assert_eq!(
            response.headers().contains_key("www-authenticate"),
            status == 401
        );
        let bytes = to_bytes(response.into_body(), 4096).await.unwrap();
        let body: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(body["error"]["code"], category);
        assert_eq!(body["error"]["error_code"], expected_reason);
        assert_eq!(body["error"]["message"], "failure");
    }
}
