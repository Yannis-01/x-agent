#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub enum OperatorMaintenancePhase {
    Ready,
    Draining,
    Maintenance,
}

#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub enum OperatorMaintenanceAction {
    Enter,
    Exit,
}

#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub struct OperatorMaintenanceState {
    pub revision: u64,
    pub phase: OperatorMaintenancePhase,
}

#[derive(Clone, Copy)]
pub struct OperatorMaintenanceCommand<'a> {
    pub request_id: &'a str,
    pub idempotency_key: &'a str,
    pub expected_revision: u64,
    pub action: OperatorMaintenanceAction,
    pub token_digest: &'a str,
}

#[derive(Clone, Eq, PartialEq)]
pub struct OperatorMaintenanceReceipt {
    pub request_id: String,
    pub idempotency_key: String,
    pub expected_revision: u64,
    pub action: OperatorMaintenanceAction,
    pub token_digest: String,
    pub state: OperatorMaintenanceState,
}

impl OperatorMaintenancePhase {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ready => "ready",
            Self::Draining => "draining",
            Self::Maintenance => "maintenance",
        }
    }
}

impl OperatorMaintenanceAction {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Enter => "enter",
            Self::Exit => "exit",
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum MaintenanceStoreError {
    #[error("maintenance state conflict")]
    Conflict,
    #[error("maintenance store unavailable")]
    Unavailable(#[source] Box<dyn std::error::Error + Send + Sync>),
}
pub trait MaintenanceStore: Send + Sync + 'static {
    fn operator_maintenance_state(&self)
    -> Result<OperatorMaintenanceState, MaintenanceStoreError>;
    fn operator_maintenance_request_id_used(
        &self,
        request_id: &str,
    ) -> Result<bool, MaintenanceStoreError>;
    fn operator_maintenance_receipt(
        &self,
        key: &str,
    ) -> Result<Option<OperatorMaintenanceReceipt>, MaintenanceStoreError>;
    fn begin_operator_maintenance(
        &self,
        command: OperatorMaintenanceCommand<'_>,
    ) -> Result<OperatorMaintenanceState, MaintenanceStoreError>;
    fn complete_operator_maintenance(
        &self,
        revision: u64,
    ) -> Result<OperatorMaintenanceState, MaintenanceStoreError>;
    fn runtime_fault(&self) -> Option<crate::recovery::RuntimeStorageFault>;
    fn current_utc_timestamp(&self) -> Result<String, MaintenanceStoreError>;
    fn list_session_ids(&self) -> Result<Vec<String>, MaintenanceStoreError>;
    fn event_head(&self, session: &str) -> Result<Option<i64>, MaintenanceStoreError>;
}
