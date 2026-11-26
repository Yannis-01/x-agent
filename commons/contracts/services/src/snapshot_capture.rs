use agent_contracts::{
    SnapshotCapture, SnapshotCaptureError, SnapshotCaptureReceipt, SnapshotCaptureRequest,
};

use std::sync::Arc;

use cordis_kernel::Service;

pub struct SnapshotCaptureService(Arc<dyn SnapshotCapture>);

impl SnapshotCaptureService {
    pub fn new(backend: Arc<dyn SnapshotCapture>) -> Self {
        Self(backend)
    }
}

impl Service for SnapshotCaptureService {
    const NAME: &'static str = "codeagent.snapshots.capture";
}

impl SnapshotCapture for SnapshotCaptureService {
    fn capture(
        &self,
        request: SnapshotCaptureRequest<'_>,
    ) -> Result<Option<SnapshotCaptureReceipt>, SnapshotCaptureError> {
        self.0.capture(request)
    }
    fn pending_sessions(&self, after: &str) -> Result<Vec<String>, SnapshotCaptureError> {
        self.0.pending_sessions(after)
    }
    fn check_pending(
        &self,
        session_id: &str,
        schema_version: &str,
    ) -> Result<bool, SnapshotCaptureError> {
        self.0.check_pending(session_id, schema_version)
    }
}
