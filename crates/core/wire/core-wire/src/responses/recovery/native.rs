use serde::{Deserialize, Serialize};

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

#[derive(Serialize)]
pub struct RecoveryResponse {
    pub state: String,
    pub sessions_checked: usize,
    pub issues: usize,
    pub recoverable_turns: usize,
}
