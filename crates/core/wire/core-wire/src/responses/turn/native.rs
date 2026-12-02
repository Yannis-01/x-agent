use serde::{Deserialize, Serialize};

#[derive(Serialize)]
pub struct TurnResponse {
    pub turn_id: String,
    pub state: String,
    pub state_version: i64,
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
