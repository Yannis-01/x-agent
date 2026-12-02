//! Profile administration responses shared by the host and clients.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Debug, Deserialize, Serialize)]
pub struct ProfileStatus {
    pub revision: u64,
    pub snapshot_id: String,
    #[serde(deserialize_with = "Option::deserialize")]
    pub previous_snapshot_id: Option<String>,
    pub schema_version: u32,
    pub rate_limit: ProfileRateLimit,
    pub plugin_health: ProfileHealth,
}

/// Current status payload. The base type keeps the original SDK fields.
#[derive(Debug, Deserialize, Serialize)]
pub struct ProfileStatusResponse {
    #[serde(flatten)]
    pub status: ProfileStatus,
    #[serde(default)]
    pub feature_flags: BTreeMap<String, bool>,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct ProfileRateLimit {
    pub token_bucket_capacity: u32,
    pub token_bucket_refill_per_second: u32,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct ProfileHealth {
    pub window_seconds: u64,
    pub error_rate_percent: u8,
    pub p95_baseline_multiplier: u8,
    pub cooldown_seconds: u64,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct ProfileReceipt {
    pub state: String,
    pub revision: u64,
    pub snapshot_id: String,
}

/// The confirmation token travels only in the response to the trusted operator.
#[derive(Deserialize, Serialize)]
pub struct ProfilePreview {
    pub state: String,
    pub revision: u64,
    pub confirmation_token: String,
    pub expires_in_seconds: u64,
    pub fields: Vec<String>,
}

#[derive(Serialize)]
#[serde(untagged)]
pub enum ProfileChangeResponse {
    Preview(ProfilePreview),
    Applied(ProfileReceipt),
}
