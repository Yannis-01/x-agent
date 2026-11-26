//! 恢复服务槽；算法、锁和 Cordis 代次由恢复插件持有。
use agent_contracts::recovery::{RecoveryError, RecoveryEvidence, RecoveryPlan, RecoveryReport};
use cordis_kernel::Service;
use std::sync::Arc;
use thiserror::Error;
#[derive(Debug, Error)]
pub enum RecoveryServiceError {
    #[error("恢复服务或其依赖已停用")]
    Unavailable,
    #[error("恢复协调器状态已损坏")]
    CoordinatorPoisoned,
    #[error(transparent)]
    Recovery(#[from] RecoveryError),
}
pub trait RecoveryServiceBackend: Send + Sync + 'static {
    fn scan(&self) -> Result<RecoveryPlan, RecoveryServiceError>;
    fn synchronize_startup(&self) -> Result<RecoveryReport, RecoveryServiceError>;
    fn last_plan(&self) -> Result<Option<RecoveryPlan>, RecoveryServiceError>;
    fn apply_plan(&self, plan: &RecoveryPlan) -> Result<usize, RecoveryServiceError>;
}
pub struct RecoveryService(Arc<dyn RecoveryServiceBackend>);
impl RecoveryService {
    pub fn new(backend: impl RecoveryServiceBackend) -> Self {
        Self(Arc::new(backend))
    }
    pub fn scan(&self) -> Result<RecoveryPlan, RecoveryServiceError> {
        self.0.scan()
    }
    pub fn synchronize_startup(&self) -> Result<RecoveryReport, RecoveryServiceError> {
        self.0.synchronize_startup()
    }
    pub fn last_plan(&self) -> Result<Option<RecoveryPlan>, RecoveryServiceError> {
        self.0.last_plan()
    }
    pub fn apply_plan(&self, plan: &RecoveryPlan) -> Result<usize, RecoveryServiceError> {
        self.0.apply_plan(plan)
    }
}
impl Service for RecoveryService {
    const NAME: &'static str = "codeagent.recovery";
}
pub trait RecoveryEvidenceServiceBackend: Send + Sync + 'static {
    fn scan(&self) -> Result<RecoveryEvidence, RecoveryServiceError>;
    fn scan_summary(&self) -> Result<RecoveryReport, RecoveryServiceError>;
}
pub struct RecoveryEvidenceService(Arc<dyn RecoveryEvidenceServiceBackend>);
impl RecoveryEvidenceService {
    pub fn new(backend: impl RecoveryEvidenceServiceBackend) -> Self {
        Self(Arc::new(backend))
    }
    pub fn scan(&self) -> Result<RecoveryEvidence, RecoveryServiceError> {
        self.0.scan()
    }
    pub fn scan_summary(&self) -> Result<RecoveryReport, RecoveryServiceError> {
        self.0.scan_summary()
    }
}
impl Service for RecoveryEvidenceService {
    const NAME: &'static str = "codeagent.recovery.evidence";
}
