//! Read port for the recovery report served by the operations plugin.
//!
//! The composition root publishes one source per startup instance. Besides the
//! two recovery reads, the source carries the snapshot schema version that the
//! current process expects and an optional host lease that must outlive a
//! cancelled read-only scan.

use agent_runtime_contracts::recovery::{RecoveryEvidence, RecoveryReport, RuntimeStorageFault};
use agent_runtime_contracts::services::RecoveryServiceError;
use cordis_rs::Service;
use std::sync::Arc;

/// Host-published recovery evidence read port.
pub trait RecoveryReportSourceBackend: Send + Sync + 'static {
    fn snapshot_schema_version(&self) -> &str;
    fn scan_evidence(&self) -> Result<RecoveryEvidence, RecoveryServiceError>;
    fn scan_summary(&self) -> Result<RecoveryReport, RecoveryServiceError>;
    fn runtime_fault(&self) -> Option<RuntimeStorageFault>;
    /// A guard that keeps the host instance alive for a read-only scan.
    fn instance_lease(&self) -> Option<Arc<dyn Send + Sync>>;
}

/// Service slot resolved by the recovery report handlers.
#[derive(Clone)]
pub struct RecoveryReportSource(Arc<dyn RecoveryReportSourceBackend>);

impl RecoveryReportSource {
    pub fn new(backend: impl RecoveryReportSourceBackend) -> Self {
        Self(Arc::new(backend))
    }

    pub fn snapshot_schema_version(&self) -> &str {
        self.0.snapshot_schema_version()
    }

    pub fn scan_evidence(&self) -> Result<RecoveryEvidence, RecoveryServiceError> {
        self.0.scan_evidence()
    }

    pub fn scan_summary(&self) -> Result<RecoveryReport, RecoveryServiceError> {
        self.0.scan_summary()
    }

    pub fn runtime_fault(&self) -> Option<RuntimeStorageFault> {
        self.0.runtime_fault()
    }

    pub fn instance_lease(&self) -> Option<Arc<dyn Send + Sync>> {
        self.0.instance_lease()
    }
}

impl Service for RecoveryReportSource {
    const NAME: &'static str = "codeagent.recovery.report.source";
}
