//! Logical Core lifecycle ports; implementations and generations stay in plugins.
use agent_runtime_activity::DetachedWritePermit;
use cordis_rs::Service;
use core_contracts::runtime_diagnostics::{CoreCliCommand, CoreFiberHealth};
use std::{ffi::OsStr, sync::Arc};

pub trait CorePrimitivesBackend: Send + Sync + 'static {
    fn admit_mount(&self) -> Option<DetachedWritePermit>;
    fn is_active(&self) -> bool;
}
#[derive(Clone)]
pub struct CorePrimitivesService(Arc<dyn CorePrimitivesBackend>);
impl CorePrimitivesService {
    pub fn new(backend: impl CorePrimitivesBackend) -> Self {
        Self(Arc::new(backend))
    }
    pub fn admit_mount(&self) -> Option<DetachedWritePermit> {
        self.0.admit_mount()
    }
    pub fn is_active(&self) -> bool {
        self.0.is_active()
    }
}
impl Service for CorePrimitivesService {
    const NAME: &'static str = "codeagent.core.primitives";
}

pub trait RuntimeSnapshotBackend: Send + Sync + 'static {
    fn snapshot(&self) -> Option<CoreFiberHealth>;
}
#[derive(Clone)]
pub struct PluginFrameworkService(Arc<dyn RuntimeSnapshotBackend>);
impl PluginFrameworkService {
    pub fn new(backend: impl RuntimeSnapshotBackend) -> Self {
        Self(Arc::new(backend))
    }
    pub fn snapshot(&self) -> Option<CoreFiberHealth> {
        self.0.snapshot()
    }
}
impl Service for PluginFrameworkService {
    const NAME: &'static str = "codeagent.plugin.framework";
}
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

pub trait CliCommandsBackend: Send + Sync + 'static {
    fn classify(&self, first: Option<&OsStr>) -> Option<CoreCliCommand>;
}
#[derive(Clone)]
pub struct CliCommandsService(Arc<dyn CliCommandsBackend>);
impl CliCommandsService {
    pub fn new(backend: impl CliCommandsBackend) -> Self {
        Self(Arc::new(backend))
    }
    pub fn classify(&self, first: Option<&OsStr>) -> Option<CoreCliCommand> {
        self.0.classify(first)
    }
}
impl Service for CliCommandsService {
    const NAME: &'static str = "codeagent.cli.integration";
}
