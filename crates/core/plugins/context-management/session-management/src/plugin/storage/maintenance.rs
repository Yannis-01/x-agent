//! 维护端口的代次接纳与已接纳事务排空。
use agent_runtime_contracts::maintenance::*;
use std::sync::Arc;
pub(super) struct ManagedMaintenanceStore {
    pub store: crate::storage::SqliteStore,
    pub gate: Arc<super::StoreGeneration>,
}
fn unavailable() -> MaintenanceStoreError {
    MaintenanceStoreError::Unavailable(Box::new(std::io::Error::other(
        "maintenance store generation closed",
    )))
}
impl MaintenanceStore for ManagedMaintenanceStore {
    fn operator_maintenance_state(
        &self,
    ) -> Result<OperatorMaintenanceState, MaintenanceStoreError> {
        let _activity = self.gate.enter().ok_or_else(unavailable)?;
        MaintenanceStore::operator_maintenance_state(&self.store)
    }
    fn operator_maintenance_request_id_used(
        &self,
        request_id: &str,
    ) -> Result<bool, MaintenanceStoreError> {
        let _activity = self.gate.enter().ok_or_else(unavailable)?;
        MaintenanceStore::operator_maintenance_request_id_used(&self.store, request_id)
    }
    fn operator_maintenance_receipt(
        &self,
        key: &str,
    ) -> Result<Option<OperatorMaintenanceReceipt>, MaintenanceStoreError> {
        let _activity = self.gate.enter().ok_or_else(unavailable)?;
        MaintenanceStore::operator_maintenance_receipt(&self.store, key)
    }
    fn begin_operator_maintenance(
        &self,
        command: OperatorMaintenanceCommand<'_>,
    ) -> Result<OperatorMaintenanceState, MaintenanceStoreError> {
        let _activity = self.gate.enter().ok_or_else(unavailable)?;
        MaintenanceStore::begin_operator_maintenance(&self.store, command)
    }
    fn complete_operator_maintenance(
        &self,
        revision: u64,
    ) -> Result<OperatorMaintenanceState, MaintenanceStoreError> {
        let _activity = self.gate.enter().ok_or_else(unavailable)?;
        MaintenanceStore::complete_operator_maintenance(&self.store, revision)
    }
    fn runtime_fault(&self) -> Option<agent_runtime_contracts::recovery::RuntimeStorageFault> {
        MaintenanceStore::runtime_fault(&self.store)
    }
    fn current_utc_timestamp(&self) -> Result<String, MaintenanceStoreError> {
        let _activity = self.gate.enter().ok_or_else(unavailable)?;
        MaintenanceStore::current_utc_timestamp(&self.store)
    }
    fn list_session_ids(&self) -> Result<Vec<String>, MaintenanceStoreError> {
        let _activity = self.gate.enter().ok_or_else(unavailable)?;
        MaintenanceStore::list_session_ids(&self.store)
    }
    fn event_head(&self, session: &str) -> Result<Option<i64>, MaintenanceStoreError> {
        let _activity = self.gate.enter().ok_or_else(unavailable)?;
        MaintenanceStore::event_head(&self.store, session)
    }
}
