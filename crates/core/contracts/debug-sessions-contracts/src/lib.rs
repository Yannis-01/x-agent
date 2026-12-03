//! Service slot of the `debug_sessions` plugin. The plugin publishes a snapshot
//! backend under this slot; consumers read runtime snapshots through it.

use cordis_rs::Service;
use core_contracts::runtime_diagnostics::CoreFiberHealth;
use core_runtime_services::RuntimeSnapshotBackend;
use std::sync::Arc;

#[derive(Clone)]
pub struct DebugSessionsService(Arc<dyn RuntimeSnapshotBackend>);

impl DebugSessionsService {
    pub fn new(backend: impl RuntimeSnapshotBackend) -> Self {
        Self(Arc::new(backend))
    }

    pub fn snapshot(&self) -> Option<CoreFiberHealth> {
        self.0.snapshot()
    }
}

impl Service for DebugSessionsService {
    const NAME: &'static str = "codeagent.debug.sessions";
}
