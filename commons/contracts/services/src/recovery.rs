//! 恢复读取和应用恢复操作的稳定服务类型。
use agent_contracts::recovery::*;
use cordis_kernel::Service;
use std::sync::Arc;

#[derive(Clone)]
pub struct RecoveryStoreService(Arc<dyn RecoveryStore>);
impl RecoveryStoreService {
    pub fn new(backend: impl RecoveryStore) -> Self {
        Self(Arc::new(backend))
    }
}
impl Service for RecoveryStoreService {
    const NAME: &'static str = "codeagent.recovery.store";
}
impl RecoveryStore for RecoveryStoreService {
    fn scan_recovery(&self, schema: &str) -> Result<RecoveryReport, RecoveryStoreError> {
        self.0.scan_recovery(schema)
    }
    fn scan_recovery_evidence(&self, schema: &str) -> Result<RecoveryEvidence, RecoveryStoreError> {
        self.0.scan_recovery_evidence(schema)
    }
    fn validate_turn_queue(&self) -> Result<(), RecoveryStoreError> {
        self.0.validate_turn_queue()
    }
    fn synchronize_session_recovery(
        &self,
        schema: &str,
    ) -> Result<RecoveryReport, RecoveryStoreError> {
        self.0.synchronize_session_recovery(schema)
    }
    fn runtime_fault(&self) -> Option<RuntimeStorageFault> {
        self.0.runtime_fault()
    }
}

#[derive(Clone)]
pub struct AppRecoveryService(Arc<dyn RecoveryApplication>);
impl AppRecoveryService {
    pub fn new(backend: impl RecoveryApplication) -> Self {
        Self(Arc::new(backend))
    }
    pub fn is_active(&self) -> bool {
        self.0.is_active()
    }
}
impl Service for AppRecoveryService {
    const NAME: &'static str = "codeagent.application.recovery";
}
impl RecoveryTarget for AppRecoveryService {
    fn restore_batch(
        &mut self,
        plan: &RecoveryPlan,
        sessions: &[String],
    ) -> Result<usize, RecoveryError> {
        self.0.restore_batch(plan, sessions)
    }
}
