//! The runtime port and its Cordis Service slot.

use crate::{SandboxAssessment, SandboxDecision, SandboxRunOutcome, SandboxRunRequest, SandboxStartError, SandboxUnavailable};
use cordis_plugin_sdk::Service;
use std::{future::Future, pin::Pin, sync::Arc};

/// A started run. Wait and terminate are both idempotent.
pub trait SandboxProcess: Send + Sync {
    /// Resolves when the command has ended and its process tree is gone.
    fn wait(&self) -> Pin<Box<dyn Future<Output = Result<SandboxRunOutcome, SandboxStartError>> + Send + '_>>;

    /// Ends the command and its whole process tree, then resolves as `wait` does.
    fn terminate(
        &self,
    ) -> Pin<Box<dyn Future<Output = Result<SandboxRunOutcome, SandboxStartError>> + Send + '_>>;
}

/// The only seam between a caller and the sandboxes of this machine.
pub trait SandboxRuntime: Send + Sync {
    /// Choose an implementation, find the needed mode and report what cannot
    /// be enforced. Starts nothing and makes no choice for the caller.
    fn assess(
        &self,
        request: Arc<SandboxRunRequest>,
    ) -> Pin<Box<dyn Future<Output = Result<SandboxAssessment, SandboxUnavailable>> + Send + '_>>;

    /// Start the command under the caller's decision. An error means the
    /// command was not started.
    fn run(
        &self,
        request: Arc<SandboxRunRequest>,
        decision: SandboxDecision,
    ) -> RunFuture<'_>;
}

/// The future of a run start: the started process, or proof it never started.
pub type RunFuture<'a> =
    Pin<Box<dyn Future<Output = Result<Box<dyn SandboxProcess>, SandboxStartError>> + Send + 'a>>;

/// Cordis service slot published by the sandbox execution plugin.
#[derive(Clone)]
pub struct SandboxRuntimeService(Arc<dyn SandboxRuntime>);

impl SandboxRuntimeService {
    pub fn new(runtime: impl SandboxRuntime + 'static) -> Self {
        Self(Arc::new(runtime))
    }
    pub fn from_shared(runtime: Arc<dyn SandboxRuntime>) -> Self {
        Self(runtime)
    }
}

impl Service for SandboxRuntimeService {
    const NAME: &'static str = "codeagent.sandbox.runtime";
}

impl SandboxRuntime for SandboxRuntimeService {
    fn assess(
        &self,
        request: Arc<SandboxRunRequest>,
    ) -> Pin<Box<dyn Future<Output = Result<SandboxAssessment, SandboxUnavailable>> + Send + '_>> {
        self.0.assess(request)
    }
    fn run(
        &self,
        request: Arc<SandboxRunRequest>,
        decision: SandboxDecision,
    ) -> RunFuture<'_> {
        self.0.run(request, decision)
    }
}