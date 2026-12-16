//! What the headless command asks of the host, and the service slot that carries it.
use cordis_plugin_sdk::Service;
use std::{future::Future, io, pin::Pin, sync::Arc};

/// One headless run, after its options were checked.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HeadlessRequest {
    /// Execution ownership; independent execution is the default.
    #[serde(default)]
    pub execution_mode: ExecutionMode,
    /// Explicit loopback service URL; it implies shared execution.
    #[serde(default)]
    pub sdk_url: Option<String>,
    /// Launcher-only selection. The service receives only the resolved directory.
    #[serde(skip)]
    pub worktree: Option<String>,
    /// A standalone model listener is not a capability of a shared client.
    #[serde(skip)]
    pub model_address: Option<std::net::SocketAddr>,
    /// Caller workspace; it never changes the host process's current directory.
    #[serde(default)]
    pub cwd: Option<std::path::PathBuf>,
    /// The text sent to the model.
    pub prompt: String,
    /// Provider and model to use; the runtime's default is used when omitted.
    pub model: Option<(String, String)>,
    /// Agent name passed to session creation and the run's agent type.
    pub agent: Option<String>,
    /// Permission mode assigned to the new session.
    pub permission_mode: Option<PermissionMode>,
    /// Absolute directories the session may read and write in addition to its working directory.
    /// They apply to this session only and are not stored anywhere.
    #[serde(default)]
    pub additional_directories: Vec<std::path::PathBuf>,
    /// Text that replaces the default system prompt.
    pub system_prompt: Option<String>,
    /// Tool names that stay available; an empty list disables every tool.
    pub allowed_tools: Option<Vec<String>>,
    /// Tool names that are never available.
    pub disallowed_tools: Vec<String>,
    /// Whether the user's prompt is printed before the reply.
    pub replay_user_messages: bool,
}

/// Permission modes accepted by session creation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum PermissionMode {
    /// Automatically accept edit operations.
    AcceptEdits,
    /// Bypass permission checks.
    BypassPermissions,
    /// Use the default permission policy.
    Default,
    /// Do not ask interactively; deny operations that require approval.
    DontAsk,
    /// Stay in planning mode and disallow mutating operations.
    Plan,
    /// Select permission behavior automatically.
    Auto,
}

/// Selects execution ownership independently of a command's lack of UI.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExecutionMode {
    /// This command owns a private runtime and private state.
    #[default]
    Standalone,
    /// A shared host owns the task beyond the connection lifetime.
    Shared,
}

/// A shared submission can be awaited without keeping a write request open.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct HeadlessAccepted {
    /// Session created by the authoritative session service.
    pub session_id: String,
    /// Submission created by the authoritative execution service.
    pub submission_id: String,
}

/// How one headless run ended.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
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
    /// Submit to the selected host and wait; only standalone owns host shutdown.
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
