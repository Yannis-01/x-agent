use serde::{Deserialize, Serialize};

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

/// 前端 prompt 提交；会话标识取自 URL 路径。
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PromptAsyncRequest {
    pub prompt: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_id: Option<String>,
}
