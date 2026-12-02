use serde::{Deserialize, Serialize};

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
