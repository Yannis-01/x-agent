use core_contracts::{ErrorCategory, ModelFailure, ModelFailureDetail};
use http::StatusCode;

pub fn status_failure(status: StatusCode) -> Option<ErrorCategory> {
    if status.is_success() {
        return None;
    }
    Some(match status {
        StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => ErrorCategory::PermissionDenied,
        StatusCode::BAD_REQUEST | StatusCode::UNPROCESSABLE_ENTITY => ErrorCategory::Validation,
        StatusCode::NOT_FOUND => ErrorCategory::NotFound,
        StatusCode::REQUEST_TIMEOUT | StatusCode::GATEWAY_TIMEOUT => ErrorCategory::Timeout,
        StatusCode::PAYLOAD_TOO_LARGE => ErrorCategory::ResourceExhausted,
        StatusCode::TOO_MANY_REQUESTS => ErrorCategory::RateLimited,
        _ => ErrorCategory::Unavailable,
    })
}

pub fn normalize_http_failure(status: StatusCode, body: Option<&[u8]>) -> ModelFailure {
    let response: Option<serde_json::Value> =
        body.and_then(|body| serde_json::from_slice(body).ok());
    let detail = response.as_ref().and_then(error_code);
    let detail = match (status, detail) {
        (
            StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN,
            Some("invalid_api_key" | "auth_expired" | "token_expired"),
        ) => Some(ModelFailureDetail::AuthExpired),
        (StatusCode::TOO_MANY_REQUESTS, Some("insufficient_quota" | "quota_exceeded")) => {
            Some(ModelFailureDetail::QuotaExhausted)
        }
        (
            StatusCode::BAD_REQUEST
            | StatusCode::UNPROCESSABLE_ENTITY
            | StatusCode::PAYLOAD_TOO_LARGE,
            Some("context_length_exceeded" | "context_window_exceeded"),
        ) => Some(ModelFailureDetail::ContextWindowExceeded),
        (
            StatusCode::BAD_REQUEST | StatusCode::UNPROCESSABLE_ENTITY,
            Some("output_limit_exceeds_window"),
        ) => Some(ModelFailureDetail::OutputLimitExceedsWindow),
        (StatusCode::PAYLOAD_TOO_LARGE, _)
        | (
            StatusCode::BAD_REQUEST | StatusCode::UNPROCESSABLE_ENTITY,
            Some("request_too_large" | "request_payload_too_large"),
        ) => Some(ModelFailureDetail::RequestPayloadTooLarge),
        (StatusCode::SERVICE_UNAVAILABLE, Some("server_overloaded" | "overloaded")) => {
            Some(ModelFailureDetail::Overloaded)
        }
        _ => None,
    };
    detail
        .map_or_else(
            || {
                status_failure(status)
                    .unwrap_or(ErrorCategory::Internal)
                    .into()
            },
            ModelFailure::from_detail,
        )
        .with_upstream_status(status.as_u16())
}

pub fn error_code(value: &serde_json::Value) -> Option<&str> {
    value
        .get("error")
        .unwrap_or(value)
        .get("code")
        .and_then(serde_json::Value::as_str)
}

pub fn embedded_failure(code: Option<&str>) -> ModelFailure {
    let detail = match code {
        Some("invalid_api_key" | "auth_expired" | "token_expired") => {
            Some(ModelFailureDetail::AuthExpired)
        }
        Some("insufficient_quota" | "quota_exceeded") => Some(ModelFailureDetail::QuotaExhausted),
        Some("context_length_exceeded" | "context_window_exceeded") => {
            Some(ModelFailureDetail::ContextWindowExceeded)
        }
        Some("output_limit_exceeds_window") => Some(ModelFailureDetail::OutputLimitExceedsWindow),
        Some("request_too_large" | "request_payload_too_large") => {
            Some(ModelFailureDetail::RequestPayloadTooLarge)
        }
        Some("server_overloaded" | "overloaded") => Some(ModelFailureDetail::Overloaded),
        _ => None,
    };
    if let Some(detail) = detail {
        return ModelFailure::from_detail(detail);
    }
    match code {
        Some("rate_limit_exceeded") => ErrorCategory::RateLimited.into(),
        Some("insufficient_permissions") => ErrorCategory::PermissionDenied.into(),
        Some("model_not_found") => ErrorCategory::NotFound.into(),
        Some("invalid_prompt") => ErrorCategory::Validation.into(),
        _ => ModelFailure::from_detail(ModelFailureDetail::Protocol),
    }
}

pub fn protocol_failure(category: ErrorCategory) -> ModelFailure {
    if category == ErrorCategory::Validation {
        ModelFailure::from_detail(ModelFailureDetail::Protocol)
    } else {
        category.into()
    }
}
