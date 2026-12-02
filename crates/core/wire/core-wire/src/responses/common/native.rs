use serde::Serialize;
use std::collections::BTreeMap;

/// 公共错误以稳定的 code 供客户端分流，detail 用于向用户展示问题。
#[derive(Serialize)]
pub struct ErrorResponse {
    #[serde(rename = "type")]
    pub error_type: String,
    pub title: String,
    pub status: u16,
    pub code: String,
    pub detail: String,
    pub instance: Option<String>,
    pub request_id: Option<String>,
    pub retryable: bool,
    pub retry_after: Option<u64>,
    pub details: BTreeMap<String, String>,
}

impl ErrorResponse {
    /// 根据稳定错误码构造兼容 Problem Details 的错误响应体。
    pub fn new(code: impl Into<String>, detail: impl Into<String>, retryable: bool) -> Self {
        let code = code.into();
        let status = match code.as_str() {
            "not_found" => 404,
            "permission_denied" => 403,
            "queue_full" | "rate_limited" | "resource_exhausted" => 429,
            "conflict"
            | "version_incompatible"
            | "side_effect_unknown"
            | "session_recovery_required" => 409,
            "unavailable" | "state_migration_failed" => 503,
            "timeout" => 504,
            "cancelled" => 499,
            "internal" => 500,
            _ => 400,
        };
        Self {
            error_type: format!("https://codeagent/errors/{code}"),
            title: code.replace('_', " "),
            status,
            code,
            detail: detail.into(),
            instance: None,
            request_id: None,
            retryable,
            retry_after: None,
            details: BTreeMap::new(),
        }
    }

    pub fn with_request_id(mut self, request_id: impl Into<String>) -> Self {
        self.request_id = Some(request_id.into());
        self
    }

    pub fn with_status(mut self, status: impl Into<u16>) -> Self {
        self.status = status.into();
        self
    }
}
