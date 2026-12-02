use serde::Serialize;

#[derive(Clone, Debug, Serialize)]
pub struct PolicyDecisionResponse {
    pub decision: String,
    pub approval_id: Option<String>,
    pub expires_at: Option<u64>,
    pub reason: Option<String>,
}
