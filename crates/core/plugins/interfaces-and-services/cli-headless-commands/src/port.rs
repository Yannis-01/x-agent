//! What the headless command asks of the host, and the service slot that carries it.
use agent_runtime_contracts::execution_and_scheduling::RuntimeLifecycle;
use agent_runtime_contracts::services::AgentRuntimeService;
use cordis_plugin_sdk::Service;
use std::{
    future::Future,
    io,
    pin::Pin,
    sync::{Arc, RwLock},
};

/// One headless run, after its options were checked.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HeadlessRequest {
    /// The text sent to the model.
    pub prompt: String,
    /// Provider and model to use; the runtime's default is used when omitted.
    pub model: Option<(String, String)>,
    /// Text that replaces the default system prompt.
    pub system_prompt: Option<String>,
    /// Tool names that stay available; an empty list disables every tool.
    pub allowed_tools: Option<Vec<String>>,
    /// Tool names that are never available.
    pub disallowed_tools: Vec<String>,
    /// Whether the user's prompt is printed before the reply.
    pub replay_user_messages: bool,
}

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
    /// Submit the request, wait for it to finish and stop the host afterwards.
    fn run(&self, request: HeadlessRequest) -> HeadlessRun;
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
    pub fn run(&self, request: HeadlessRequest) -> HeadlessRun {
        let backend = self.0.clone();
        Box::pin(async move { backend.run(request).await })
    }
}

impl Service for HeadlessService {
    const NAME: &'static str = "codeagent.cli.headless-run";
}

/// Remembers the agent runtime of the current plugin generation.
///
/// The service replaces its model catalog when it starts listening, and the agent
/// runtime restarts with it. A component that requires the runtime is restarted as
/// well, so what this records is always the generation that is accepting work.
#[derive(Clone, Default)]
pub struct RuntimeCapture(Arc<RwLock<Option<Arc<AgentRuntimeService>>>>);

impl RuntimeCapture {
    /// The runtime recorded most recently, when its generation still accepts work.
    pub fn open(&self) -> Option<Arc<AgentRuntimeService>> {
        self.0
            .read()
            .ok()
            .and_then(|slot| slot.clone())
            .filter(|runtime| runtime.api.lifecycle() == RuntimeLifecycle::Open)
    }

    pub(crate) fn record(&self, runtime: Arc<AgentRuntimeService>) {
        if let Ok(mut slot) = self.0.write() {
            *slot = Some(runtime);
        }
    }
}
