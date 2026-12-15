use agent_runtime_contracts::recovery::{
    RecoveryEvidence, RecoveryReport, RecoveryState, RuntimeStorageFault,
};
use agent_runtime_contracts::services::RecoveryServiceError;
use std::sync::Arc;
use updates_and_operations_contracts::recovery::{
    RecoveryReportSource, RecoveryReportSourceBackend,
};

struct Source;

impl RecoveryReportSourceBackend for Source {
    fn snapshot_schema_version(&self) -> &str {
        "v1"
    }

    fn scan_evidence(&self) -> Result<RecoveryEvidence, RecoveryServiceError> {
        Ok(RecoveryEvidence {
            report: report(),
            unknown_side_effects: 0,
            unknown_side_effects_by_session: Vec::new(),
        })
    }

    fn scan_summary(&self) -> Result<RecoveryReport, RecoveryServiceError> {
        Ok(report())
    }

    fn runtime_fault(&self) -> Option<RuntimeStorageFault> {
        None
    }

    fn instance_lease(&self) -> Option<Arc<dyn Send + Sync>> {
        None
    }
}

fn report() -> RecoveryReport {
    RecoveryReport {
        state: RecoveryState::Ready,
        sessions_checked: 0,
        last_sequence_by_session: Vec::new(),
        last_snapshot_by_session: Vec::new(),
        recoverable_turns: Vec::new(),
        issues: Vec::new(),
    }
}

#[test]
fn source_delegates_the_schema_and_recovery_reads() {
    let source = RecoveryReportSource::new(Source);
    assert_eq!(source.snapshot_schema_version(), "v1");
    assert_eq!(source.scan_summary().unwrap().state, RecoveryState::Ready);
    assert_eq!(
        source.scan_evidence().unwrap().report.state,
        RecoveryState::Ready
    );
    assert!(source.runtime_fault().is_none());
    assert!(source.instance_lease().is_none());
}
