//! Host-facing ACP connection and the Core operations available to an adapter.
use cordis_rs::Service;
use futures_util::{future::BoxFuture, stream::BoxStream};
use serde_json::Value;
use std::{io, sync::Arc};
use tokio::io::{AsyncRead, AsyncWrite};

/// One IDE connection. The caller owns the process and chooses stdio or another transport.
pub struct AcpTransport {
    /// Cancel this connection and wait for serve to return before reusing the kernel.
    pub cancellation: core_contracts::CancellationToken,
    /// Inbound newline-delimited JSON-RPC frames.
    pub input: Box<dyn AsyncRead + Send + Unpin>,
    /// Outbound responses, notifications and reverse requests.
    pub output: Box<dyn AsyncWrite + Send + Unpin>,
}

impl AcpTransport {
    /// Create a connection over host-supplied streams.
    pub fn new(
        input: impl AsyncRead + Send + Unpin + 'static,
        output: impl AsyncWrite + Send + Unpin + 'static,
    ) -> Self {
        Self {
            input: Box::new(input),
            output: Box::new(output),
            cancellation: Default::default(),
        }
    }
}

/// A replacement provides the whole connection, including its sessions and reverse requests.
/// EOF, transport loss or generation retirement must release connection-owned work.
pub trait AcpEndpoint: Send + Sync + 'static {
    /// Drive one connection to completion. The default provider accepts one active IDE per kernel binding.
    fn serve(&self, transport: AcpTransport) -> BoxFuture<'_, io::Result<()>>;
}

/// Service consumed by ACP hosts. Obtain it through Cordis for each connection.
pub struct AcpIntegrationService(pub Arc<dyn AcpEndpoint>);
impl Service for AcpIntegrationService {
    const NAME: &'static str = "codeagent.acp.integration.v0";
}

/// Operations used by the ACP projection. Parameters and results follow the corresponding Core HTTP route.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum AcpOperation {
    /// Look up a session by sessionID and directory.
    SessionGet,
    /// Create a session with permission_mode, metadata and directory.
    SessionCreate,
    /// Fork sessionID in directory and return the new session.
    SessionFork,
    /// List sessions for the optional directory.
    SessionList,
    /// Read the message history of sessionID in directory.
    SessionMessages,
    /// Interrupt outstanding work on sessionID.
    SessionAbort,
    /// Update the permission_mode of sessionID.
    SessionUpdate,
    /// Change the working directory of sessionID.
    SessionCd,
    /// Submit a turn with parts, format, optional model, sessionID and directory.
    PromptAsync,
    /// List the providers and models for directory.
    ConfigProviders,
    /// List the agents available in directory.
    AppAgents,
    /// List the commands available in directory.
    CommandList,
    /// List invocable skills, including bundled skills.
    SkillList,
    /// Read the current global configuration.
    ConfigGet,
    /// Read the effective model for the supplied sessionID.
    SessionGetModel,
    /// Set the model for the supplied sessionID.
    SessionSelectModel,
    /// Register a transient MCP server for a session.
    McpAdd,
    /// Resolve requestID with once, always or reject.
    PermissionReply,
    /// Return the ordered list of answers for requestID.
    QuestionReply,
    /// Reject question requestID.
    QuestionReject,
}

impl AcpOperation {
    /// Stable operation identifier for this ACP kernel call.
    pub const fn id(self) -> &'static str {
        match self {
            Self::SessionGet => "session.get",
            Self::SessionCreate => "session.create",
            Self::SessionFork => "session.fork",
            Self::SessionList => "session.list",
            Self::SessionMessages => "session.messages",
            Self::SessionAbort => "session.abort",
            Self::SessionUpdate => "session.update",
            Self::SessionCd => "session.cd",
            Self::PromptAsync => "session.prompt_async",
            Self::ConfigProviders => "config.providers",
            Self::AppAgents => "app.agents",
            Self::CommandList => "command.list",
            Self::SkillList => "skill.list",
            Self::ConfigGet => "global.config.get",
            Self::SessionGetModel => "session.model.get",
            Self::SessionSelectModel => "session.model.select",
            Self::McpAdd => "mcp.add",
            Self::PermissionReply => "permission.reply",
            Self::QuestionReply => "question.reply",
            Self::QuestionReject => "question.reject",
        }
    }
}

/// Cancellation of the plugin generation hosting the connection.
pub use cordis_rs::GenerationCancellation as AcpCancellation;

/// IDE command results that cannot be inferred from the text sent to the model.
pub enum AcpCommandOutcome {
    /// Continue the original prompt as a regular model turn.
    Unhandled,
    /// Emit one assistant text update and end the turn.
    Text(String),
    /// Run a model turn using this text.
    Submit(String),
    /// A command such as /fork created a session; retain the original session as well.
    NewSession {
        /// ID returned by the kernel.
        id: String,
        /// Optional explanation to display on the original session.
        message: Option<String>,
    },
}

/// A slash command executes in the requesting session and project.
pub struct AcpCommand<'a> {
    /// ACP session addressed by this prompt.
    pub session_id: &'a str,
    /// Current project directory.
    pub directory: &'a str,
    /// Command name without the leading slash.
    pub name: &'a str,
    /// Remaining command-line text.
    pub arguments: &'a str,
    /// Model chosen for the current session.
    pub model: &'a str,
    /// Progress messages displayed by the adapter while the command is running.
    pub progress: tokio::sync::mpsc::Sender<String>,
}

/// A connection's stream of unwrapped Core events.
pub type AcpEventStream<'a> = BoxStream<'a, io::Result<Value>>;

/// Host bindings use v2 operation IDs and SDK parameter names. The host supplies the
/// credentials and project scope; the IDE never supplies an operation name or a bearer token.
pub trait AcpKernel: Send + Sync + 'static {
    /// Whether mixed text and image prompts can reach the model.
    fn supports_image_prompts(&self) -> bool {
        false
    }
    /// Whether the host can connect to legacy SSE MCP servers.
    fn supports_mcp_sse(&self) -> bool {
        false
    }
    /// Reserve an editable session until it closes. Isolated kernels need no lease.
    fn claim_session(&self, _id: &str) -> io::Result<Option<Box<dyn Send + Sync>>> {
        Ok(None)
    }
    /// Execute a Core operation, returning its decoded data or an error.
    /// Prompt submission returns the standard started or queued receipt.
    fn call(&self, operation: AcpOperation, parameters: Value) -> BoxFuture<'_, io::Result<Value>>;
    /// Execute a command using the host’s available providers. Unknown commands return `Unhandled`.
    fn command<'a>(
        &'a self,
        _request: AcpCommand<'a>,
    ) -> BoxFuture<'a, io::Result<AcpCommandOutcome>> {
        Box::pin(async { Ok(AcpCommandOutcome::Unhandled) })
    }
    /// Subscribe independently for this connection to unwrapped Core events.
    fn events(&self) -> AcpEventStream<'_>;
    /// Finish subscribing before returning, so the first prompt cannot race the subscription.
    fn subscribe_events(&self) -> BoxFuture<'_, io::Result<AcpEventStream<'_>>> {
        Box::pin(async { Ok(self.events()) })
    }
    /// Original queue entries with _cac_sessionId, task_id, tool_use_id, agent_type and message.
    fn subagents(&self) -> Option<BoxStream<'_, io::Result<Value>>> {
        None
    }
}

/// Injected binding to the Core instance selected by the host.
pub struct AcpKernelService(pub Arc<dyn AcpKernel>);
impl Service for AcpKernelService {
    const NAME: &'static str = "codeagent.acp.kernel";
}
