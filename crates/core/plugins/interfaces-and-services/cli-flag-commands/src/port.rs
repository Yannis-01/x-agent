//! The host port the `--health-check` flag calls.
use cordis_plugin_sdk::Service;
use std::{future::Future, io, pin::Pin, sync::Arc};

/// One health probe; it resolves when the probe has a verdict.
pub type HealthCheckRun = Pin<Box<dyn Future<Output = Result<(), io::Error>> + Send>>;

/// Starts a disposable service and reports whether it becomes healthy.
pub trait HealthCheckBackend: Send + Sync + 'static {
    /// Run the probe.
    fn check(&self) -> HealthCheckRun;
}

/// Service slot the host fills so the flag command group can run the probe.
#[derive(Clone)]
pub struct HealthCheckService(Arc<dyn HealthCheckBackend>);

impl HealthCheckService {
    /// Publish the host's backend.
    pub fn new(backend: impl HealthCheckBackend) -> Self {
        Self(Arc::new(backend))
    }
    /// Publish a backend the host already shares.
    pub fn shared(backend: Arc<dyn HealthCheckBackend>) -> Self {
        Self(backend)
    }
    /// Run the probe.
    pub fn check(&self) -> HealthCheckRun {
        let backend = self.0.clone();
        Box::pin(async move { backend.check().await })
    }
}

impl Service for HealthCheckService {
    const NAME: &'static str = "codeagent.cli.health-check";
}
