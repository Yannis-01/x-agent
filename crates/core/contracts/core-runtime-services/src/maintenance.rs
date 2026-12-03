//! 人工维护的状态协调和宿主环境端口。
use agent_runtime_activity::{DetachedWritePermit, DetachedWrites, WriteEpoch};
pub use agent_runtime_contracts::maintenance::*;
use futures_util::future::BoxFuture;
use serde::Deserialize;
use std::sync::Arc;
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MaintenanceCommand {
    pub request_id: String,
    pub idempotency_key: String,
    pub expected_revision: u64,
    pub confirmation_token: Option<String>,
}

#[derive(Clone, Copy, Debug)]
pub enum MaintenanceFailure {
    Conflict,
    Unavailable,
    DrainIncomplete,
}

impl From<MaintenanceStoreError> for MaintenanceFailure {
    fn from(error: MaintenanceStoreError) -> Self {
        match error {
            MaintenanceStoreError::Conflict => Self::Conflict,
            _ => Self::Unavailable,
        }
    }
}
pub type MaintenanceDrain = BoxFuture<'static, Result<(), MaintenanceFailure>>;
#[derive(Clone, Copy)]
pub enum MaintenanceStatus {
    Entered,
    Completed,
}
pub trait MaintenanceEnvironment: Send + Sync + 'static {
    fn begin_drain(&self) -> Result<Option<MaintenanceDrain>, MaintenanceFailure>;
    fn resume_dispatch(&self) -> BoxFuture<'_, Result<(), MaintenanceFailure>>;
    fn settle_startup(&self) -> BoxFuture<'_, Result<(), MaintenanceFailure>>;
    fn check_exit(&self) -> BoxFuture<'_, Result<(), MaintenanceFailure>>;
    fn publish_status(&self, status: MaintenanceStatus) -> BoxFuture<'_, ()>;
}
pub struct MaintenanceConfig {
    pub business: DetachedWrites,
    pub background: DetachedWrites,
    pub environment: Arc<dyn MaintenanceEnvironment>,
    pub snapshot_schema: String,
}
pub struct MaintenancePermit {
    _lease: Box<dyn Send>,
}
impl MaintenancePermit {
    pub fn new(permit: impl Send + 'static) -> Self {
        Self {
            _lease: Box::new(permit),
        }
    }
}
#[derive(Clone, Copy, Eq, PartialEq)]
pub struct MaintenanceWrite(pub WriteEpoch);
pub trait MaintenanceControlBackend: Send + Sync + 'static {
    fn is_active(&self) -> bool;
    fn admit(&self) -> Result<DetachedWritePermit, MaintenanceFailure>;
    fn status(&self) -> BoxFuture<'_, Result<OperatorMaintenanceState, MaintenanceFailure>>;
    fn preview(
        &self,
        action: OperatorMaintenanceAction,
        command: MaintenanceCommand,
    ) -> BoxFuture<'_, Result<(String, u64), MaintenanceFailure>>;
    fn guard_write(&self, marker: MaintenanceWrite) -> BoxFuture<'_, Option<MaintenancePermit>>;
    fn apply(
        &self,
        activity: DetachedWritePermit,
        action: OperatorMaintenanceAction,
        command: MaintenanceCommand,
        digest: String,
    ) -> BoxFuture<'_, Result<OperatorMaintenanceState, MaintenanceFailure>>;
}
#[derive(Clone)]
pub struct MaintenanceControl(Arc<dyn MaintenanceControlBackend>);
impl MaintenanceControl {
    pub fn from_backend(backend: impl MaintenanceControlBackend) -> Self {
        Self(Arc::new(backend))
    }
    pub fn is_active(&self) -> bool {
        self.0.is_active()
    }
    pub fn admit(&self) -> Result<DetachedWritePermit, MaintenanceFailure> {
        self.0.admit()
    }
    pub async fn status(&self) -> Result<OperatorMaintenanceState, MaintenanceFailure> {
        self.0.status().await
    }
    pub async fn preview(
        &self,
        action: OperatorMaintenanceAction,
        command: MaintenanceCommand,
    ) -> Result<(String, u64), MaintenanceFailure> {
        self.0.preview(action, command).await
    }
    pub async fn guard_write(&self, marker: MaintenanceWrite) -> Option<MaintenancePermit> {
        self.0.guard_write(marker).await
    }
    pub async fn apply(
        &self,
        activity: DetachedWritePermit,
        action: OperatorMaintenanceAction,
        command: MaintenanceCommand,
        digest: String,
    ) -> Result<OperatorMaintenanceState, MaintenanceFailure> {
        self.0.apply(activity, action, command, digest).await
    }
}
impl cordis_rs::Service for MaintenanceControl {
    const NAME: &'static str = "codeagent.maintenance.control";
}
#[derive(Clone)]
pub struct MaintenanceStoreService(pub Arc<dyn MaintenanceStore>);
impl cordis_rs::Service for MaintenanceStoreService {
    const NAME: &'static str = "codeagent.storage.maintenance";
}
impl MaintenanceStore for MaintenanceStoreService {
    fn operator_maintenance_state(
        &self,
    ) -> Result<OperatorMaintenanceState, MaintenanceStoreError> {
        self.0.operator_maintenance_state()
    }
    fn operator_maintenance_request_id_used(
        &self,
        request_id: &str,
    ) -> Result<bool, MaintenanceStoreError> {
        self.0.operator_maintenance_request_id_used(request_id)
    }
    fn operator_maintenance_receipt(
        &self,
        key: &str,
    ) -> Result<Option<OperatorMaintenanceReceipt>, MaintenanceStoreError> {
        self.0.operator_maintenance_receipt(key)
    }
    fn begin_operator_maintenance(
        &self,
        command: OperatorMaintenanceCommand<'_>,
    ) -> Result<OperatorMaintenanceState, MaintenanceStoreError> {
        self.0.begin_operator_maintenance(command)
    }
    fn complete_operator_maintenance(
        &self,
        revision: u64,
    ) -> Result<OperatorMaintenanceState, MaintenanceStoreError> {
        self.0.complete_operator_maintenance(revision)
    }
    fn runtime_fault(&self) -> Option<agent_runtime_contracts::recovery::RuntimeStorageFault> {
        self.0.runtime_fault()
    }
    fn current_utc_timestamp(&self) -> Result<String, MaintenanceStoreError> {
        self.0.current_utc_timestamp()
    }
    fn list_session_ids(&self) -> Result<Vec<String>, MaintenanceStoreError> {
        self.0.list_session_ids()
    }
    fn event_head(&self, session: &str) -> Result<Option<i64>, MaintenanceStoreError> {
        self.0.event_head(session)
    }
}
