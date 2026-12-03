//! Host-specific response projections over the public wire contracts.

use serde::Serialize;

pub use core_wire::{
    ApprovalRespondRequest, BackupRecoveryReadiness, BackupRecoveryTiming, CancelTurnRequest,
    CapabilitiesResponse, CapabilityHttpRequest, CreateSessionRequest, ErrorResponse,
    EventBatchResponse, EventQuery, EventView, HealthResponse, PolicyDecisionResponse,
    PromptAsyncReceipt, PromptAsyncRequest, RecoveryResponse, ResumeTurnRequest, SessionResponse,
    SubmitTurnRequest, TurnResponse,
};

#[derive(Serialize)]
pub struct ServiceStatusResponse {
    pub status: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub storage_fault: Option<codeagent_plugin_session_management::storage::RuntimeStorageFault>,
    pub active_sessions: usize,
    pub last_successful_full_backup_unix_seconds: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub backup_retention_days: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_backup_recovery: Option<BackupRecoveryTiming>,
    pub can_stop: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub can_logout: Option<bool>,
    pub can_create_backup: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub desktop_notification_delivery: Option<crate::desktop_notifications::DesktopDeliveryStatus>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub observations: Option<crate::RuntimeObservations>,
}

/// 快照供客户端初始化或修复投影，last_sequence 标识它覆盖的持久事件边界。
#[derive(Serialize)]
pub struct SessionSnapshotResponse {
    pub session_id: String,
    pub state: String,
    pub state_version: i64,
    pub snapshot_id: Option<String>,
    pub last_sequence: i64,
    pub snapshot_json: Option<String>,
    pub schema_version: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub retention_until_unix_seconds: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub branch_catalog: Option<session_management_contracts::SessionBranchCatalog>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model_selection: Option<core_wire::ModelReference>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) recovery: Option<SessionRecoveryView>,
}

#[derive(Serialize)]
pub(crate) struct SessionRecoveryView {
    pub state: String,
    pub revision: i64,
    pub issue_code: String,
    pub sequence: Option<i64>,
}
