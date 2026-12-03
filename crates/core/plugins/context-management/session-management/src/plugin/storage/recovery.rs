//! SQLite 恢复端口适配，错误分类及恢复事务保持在存储实现中。
use crate::storage::{SqliteStore, StorageError};
use agent_runtime_contracts::recovery::*;
use std::sync::Arc;

impl From<StorageError> for RecoveryError {
    fn from(error: StorageError) -> Self {
        Self::Storage(error.into())
    }
}

impl From<StorageError> for RecoveryStoreError {
    fn from(error: StorageError) -> Self {
        match error {
            StorageError::Recovery(message) => Self::Recovery(message),
            StorageError::RuntimeFault(fault) => Self::RuntimeFault(fault),
            other => Self::Backend(Box::new(other)),
        }
    }
}
impl From<RecoveryStoreError> for StorageError {
    fn from(error: RecoveryStoreError) -> Self {
        match error {
            RecoveryStoreError::Recovery(message) => Self::Recovery(message),
            RecoveryStoreError::RuntimeFault(fault) => Self::RuntimeFault(fault),
            RecoveryStoreError::Backend(error) => match error.downcast::<StorageError>() {
                Ok(error) => *error,
                Err(error) => Self::Recovery(error.to_string()),
            },
        }
    }
}
impl RecoveryStore for SqliteStore {
    fn scan_recovery(&self, schema: &str) -> Result<RecoveryReport, RecoveryStoreError> {
        SqliteStore::scan_recovery(self, schema).map_err(Into::into)
    }
    fn scan_recovery_evidence(&self, schema: &str) -> Result<RecoveryEvidence, RecoveryStoreError> {
        SqliteStore::scan_recovery_evidence(self, schema).map_err(Into::into)
    }
    fn validate_turn_queue(&self) -> Result<(), RecoveryStoreError> {
        SqliteStore::validate_turn_queue(self).map_err(Into::into)
    }
    fn synchronize_session_recovery(
        &self,
        schema: &str,
    ) -> Result<RecoveryReport, RecoveryStoreError> {
        SqliteStore::synchronize_session_recovery(self, schema).map_err(Into::into)
    }
    fn runtime_fault(&self) -> Option<RuntimeStorageFault> {
        SqliteStore::runtime_fault(self)
    }
}
pub(super) struct ManagedRecoveryStore {
    pub store: SqliteStore,
    pub gate: Arc<super::StoreGeneration>,
}
impl ManagedRecoveryStore {
    fn active(&self) -> Result<agent_runtime_activity::DetachedWritePermit, RecoveryStoreError> {
        self.gate
            .enter()
            .ok_or_else(|| RecoveryStoreError::Recovery("storage generation unavailable".into()))
    }
}
impl RecoveryStore for ManagedRecoveryStore {
    fn scan_recovery(&self, schema: &str) -> Result<RecoveryReport, RecoveryStoreError> {
        let _activity = self.active()?;
        RecoveryStore::scan_recovery(&self.store, schema)
    }
    fn scan_recovery_evidence(&self, schema: &str) -> Result<RecoveryEvidence, RecoveryStoreError> {
        let _activity = self.active()?;
        RecoveryStore::scan_recovery_evidence(&self.store, schema)
    }
    fn validate_turn_queue(&self) -> Result<(), RecoveryStoreError> {
        let _activity = self.active()?;
        RecoveryStore::validate_turn_queue(&self.store)
    }
    fn synchronize_session_recovery(
        &self,
        schema: &str,
    ) -> Result<RecoveryReport, RecoveryStoreError> {
        let _activity = self.active()?;
        RecoveryStore::synchronize_session_recovery(&self.store, schema)
    }
    fn runtime_fault(&self) -> Option<RuntimeStorageFault> {
        self.store.runtime_fault()
    }
}
