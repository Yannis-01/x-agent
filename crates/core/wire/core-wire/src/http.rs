//! HTTP 协议 DTO 与稳定错误码。字段和 serde 属性共同定义公开接口。

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Serialize)]
pub struct HealthResponse {
    pub status: &'static str,
    pub service: &'static str,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct CreateSessionRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idempotency_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub config_profile: Option<String>,
}

#[derive(Serialize)]
pub struct SessionResponse {
    pub session_id: String,
    pub state: &'static str,
}

/// request_id 用于追踪，idempotency_key 绑定同一次提交的持久回执。
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SubmitTurnRequest {
    pub request_id: String,
    pub idempotency_key: String,
    pub input: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch_id: Option<String>,
    #[serde(default)]
    pub client_capabilities: Vec<String>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct CancelTurnRequest {
    pub request_id: String,
    pub idempotency_key: String,
    pub reason: String,
    pub state_version: i64,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ResumeTurnRequest {
    pub request_id: String,
    pub idempotency_key: String,
    pub state_version: i64,
}

#[derive(Serialize)]
pub struct TurnResponse {
    pub turn_id: String,
    pub state: String,
    pub state_version: i64,
}

/// 前端 prompt 提交；会话标识取自 URL 路径。
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PromptAsyncRequest {
    pub prompt: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_id: Option<String>,
}

/// 立即受理回执。state 为 started 或 queued，标识用于后续等待终态。
#[derive(Deserialize, Serialize)]
pub struct PromptAsyncReceipt {
    pub session_id: String,
    pub submission_id: String,
    pub instance_id: String,
    pub state: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub queue_position: Option<usize>,
}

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

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct BackupRecoveryTiming {
    pub duration_millis: u64,
    pub completed_at_unix_seconds: u64,
    pub reached: BackupRecoveryReadiness,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum BackupRecoveryReadiness {
    ReadOnlyMaintenance,
}

#[derive(Deserialize, Serialize)]
pub struct EventQuery {
    pub cursor: Option<String>,
    pub limit: Option<usize>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct CapabilityHttpRequest {
    pub request_id: String,
    pub subject_id: String,
    pub session_id: String,
    pub turn_id: String,
    pub plugin_id: String,
    pub plugin_version: String,
    pub capability: String,
    pub action: String,
    pub parameter_digest: String,
    #[serde(default)]
    pub permissions: Vec<String>,
    pub risk: String,
    pub policy_version: String,
    /// 兼容旧客户端的输入字段，审批有效期由服务端计算。
    #[serde(default)]
    pub now: u64,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ApprovalRespondRequest {
    #[serde(flatten)]
    pub capability: CapabilityHttpRequest,
    pub decision: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idempotency_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn_state_version: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval_id: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct PolicyDecisionResponse {
    pub decision: String,
    pub approval_id: Option<String>,
    pub expires_at: Option<u64>,
    pub reason: Option<String>,
}

#[derive(Serialize)]
pub struct EventView {
    pub event_id: String,
    pub event_type: String,
    pub event_version: i64,
    pub session_id: String,
    pub turn_id: Option<String>,
    pub sequence: i64,
    pub cursor: String,
    pub durability: &'static str,
    pub payload_json: Option<String>,
    pub payload_digest: String,
    pub occurred_at: String,
}

#[derive(Serialize)]
pub struct EventBatchResponse {
    pub session_id: String,
    pub events: Vec<EventView>,
    pub next_cursor: Option<String>,
    pub has_more: bool,
}

#[derive(Serialize)]
pub struct CapabilitiesResponse {
    pub protocol_version: &'static str,
    pub transports: Vec<&'static str>,
    pub features: Vec<&'static str>,
}

#[derive(Serialize)]
pub struct RecoveryResponse {
    pub state: String,
    pub sessions_checked: usize,
    pub issues: usize,
    pub recoverable_turns: usize,
}
