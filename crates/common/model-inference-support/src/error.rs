use core_contracts::{ErrorCategory, ModelFailure, ModelFailureDetail};
use http::StatusCode;
use regex::Regex;
use serde::Deserialize;
use serde_json::Value;
use std::sync::LazyLock;

// Match the same quota phrases as DSH's isQuotaExceededError.
static QUOTA_ERROR: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?ix)(?-u:\b)(?:
            insufficient[\s_-]+(?:quota|balance|credits?)
            |(?:quota|usage[\s_-]+limit)[\s_-]+(?:exceeded|exhausted|reached)
            |exceed(?:ed|s)?[\s_-]+(?:(?:your|the)[\s_-]+)?(?:current[\s_-]+)?quota
            |(?:balance|credits?)[\s_-]+(?:exhausted|depleted)
            |out[\s_-]+of[\s_-]+(?:credits?|budget)
        )(?-u:\b)",
    )
    .expect("valid quota error pattern")
});

/// Upstream error fields used by the OpenAI-compatible codecs.
/// A provider can omit fields or send values other than strings.
#[derive(Default, Deserialize)]
#[serde(default)]
pub struct UpstreamError {
    code: Value,
    #[serde(rename = "type")]
    kind: Value,
    message: Value,
}

impl UpstreamError {
    pub fn from_body(body: &[u8]) -> Option<Self> {
        let mut response: Value = serde_json::from_slice(body).ok()?;
        let error = match response.get_mut("error") {
            Some(error) => error.take(),
            None => response,
        };
        error.as_object()?;
        serde_json::from_value(error).ok()
    }

    fn has_permission_type(&self) -> bool {
        matches!(
            self.kind.as_str(),
            Some("authentication_error" | "permission_error")
        )
    }

    fn auth_expired(&self) -> bool {
        matches!(
            self.code.as_str(),
            Some("invalid_api_key" | "auth_expired" | "token_expired")
        )
    }

    fn quota_exhausted(&self) -> bool {
        let detail = [
            self.kind.as_str().unwrap_or_default(),
            self.code.as_str().unwrap_or_default(),
            self.message.as_str().unwrap_or_default(),
        ]
        .join(" ");
        QUOTA_ERROR.is_match(&detail)
    }

    pub fn embedded_failure(&self) -> ModelFailure {
        if self.auth_expired() {
            return ModelFailure::from_detail(ModelFailureDetail::AuthExpired);
        }
        if self.has_permission_type() || self.code.as_str() == Some("insufficient_permissions") {
            return ErrorCategory::PermissionDenied.into();
        }
        if self.quota_exhausted() {
            return ModelFailure::from_detail(ModelFailureDetail::QuotaExhausted);
        }
        let detail = match self.code.as_str() {
            Some("context_length_exceeded" | "context_window_exceeded") => {
                Some(ModelFailureDetail::ContextWindowExceeded)
            }
            Some("output_limit_exceeds_window") => {
                Some(ModelFailureDetail::OutputLimitExceedsWindow)
            }
            Some("request_too_large" | "request_payload_too_large") => {
                Some(ModelFailureDetail::RequestPayloadTooLarge)
            }
            Some("server_overloaded" | "overloaded") => Some(ModelFailureDetail::Overloaded),
            _ => None,
        };
        if let Some(detail) = detail {
            return ModelFailure::from_detail(detail);
        }
        match self.code.as_str() {
            Some("rate_limit_exceeded") => ErrorCategory::RateLimited.into(),
            Some("model_not_found") => ErrorCategory::NotFound.into(),
            Some("invalid_prompt") => ErrorCategory::Validation.into(),
            _ => ModelFailure::from_detail(ModelFailureDetail::Protocol),
        }
    }
}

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
    let error = body.and_then(UpstreamError::from_body).unwrap_or_default();
    let failure = if matches!(status, StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN)
        || error.has_permission_type()
    {
        if error.auth_expired() {
            ModelFailure::from_detail(ModelFailureDetail::AuthExpired)
        } else {
            ErrorCategory::PermissionDenied.into()
        }
    } else if status == StatusCode::PAYMENT_REQUIRED || error.quota_exhausted() {
        ModelFailure::from_detail(ModelFailureDetail::QuotaExhausted)
    } else {
        let detail = match (status, error.code.as_str()) {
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
        detail.map_or_else(
            || {
                status_failure(status)
                    .unwrap_or(ErrorCategory::Internal)
                    .into()
            },
            ModelFailure::from_detail,
        )
    };
    failure.with_upstream_status(status.as_u16())
}

pub fn protocol_failure(category: ErrorCategory) -> ModelFailure {
    if category == ErrorCategory::Validation {
        ModelFailure::from_detail(ModelFailureDetail::Protocol)
    } else {
        category.into()
    }
}
