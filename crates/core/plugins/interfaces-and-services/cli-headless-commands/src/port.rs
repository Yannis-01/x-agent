//! What the headless command asks of the host, and the service slot that carries it.
use cordis_plugin_sdk::Service;
use std::{future::Future, io, pin::Pin, sync::Arc};

/// How one headless run ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HeadlessOutcome {
    /// The final model reply, when the run produced one.
    pub reply: Option<String>,
    /// Why the run produced no reply, when it did not.
    pub failure: Option<String>,
}

/// The host's execution of one prompt; it resolves when the run ends.
pub type HeadlessRun = Pin<Box<dyn Future<Output = io::Result<HeadlessOutcome>> + Send>>;

/// Runs one prompt on the host's assembled agent runtime.
pub trait HeadlessBackend: Send + Sync + 'static {
    /// Submit the prompt, wait for it to finish and stop the host afterwards.
    fn run(&self, prompt: String) -> HeadlessRun;
}

/// Service slot the host fills so the headless command can run a prompt.
#[derive(Clone)]
pub struct HeadlessService(Arc<dyn HeadlessBackend>);

impl HeadlessService {
    /// Publish the host's backend.
    pub fn new(backend: impl HeadlessBackend) -> Self {
        Self(Arc::new(backend))
    }
    /// Publish a backend the host already shares.
    pub fn shared(backend: Arc<dyn HeadlessBackend>) -> Self {
        Self(backend)
    }
    /// Run one prompt.
    pub fn run(&self, prompt: String) -> HeadlessRun {
        let backend = self.0.clone();
        Box::pin(async move { backend.run(prompt).await })
    }
}

impl Service for HeadlessService {
    const NAME: &'static str = "codeagent.cli.headless-run";
}
