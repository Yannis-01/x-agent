use super::{
    AgentId, AgentInstanceId, LoopOutcome, LoopStatus, RunId, RuntimeId, SubmissionId, UsageSummary,
};
use crate::{CancellationToken, SessionId};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, sync::Arc, time::Duration};

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct Attachment {
    pub name: String,
    pub media_type: Option<String>,
    pub content: Vec<u8>,
}
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct Prompt {
    pub text: String,
    #[serde(default)]
    pub attachments: Vec<Attachment>,
}
impl Prompt {
    pub fn text(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            ..Self::default()
        }
    }
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct ToolPolicy {
    pub allow: Option<Vec<String>>,
    #[serde(default)]
    pub deny: Vec<String>,
}
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct ModelRef {
    pub provider: String,
    pub model: String,
    pub reasoning_effort: Option<String>,
    pub max_tokens: Option<u64>,
}
impl ModelRef {
    pub fn new(provider: impl Into<String>, model: impl Into<String>) -> Self {
        Self {
            provider: provider.into(),
            model: model.into(),
            ..Self::default()
        }
    }
}
pub type AgentExtras = BTreeMap<String, serde_json::Value>;

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct AgentOptions {
    pub agent_id: AgentId,
    pub parent_agent_id: Option<AgentId>,
    pub agent_name: String,
    pub agent_type: String,
    pub system_prompt: String,
    #[serde(default)]
    pub extras: AgentExtras,
    pub tool_policy: Option<ToolPolicy>,
    pub model: Option<ModelRef>,
}
impl AgentOptions {
    pub fn new(agent_id: AgentId, name: impl Into<String>) -> Self {
        Self {
            agent_id,
            agent_name: name.into(),
            agent_type: "assistant".into(),
            ..Self::default()
        }
    }
}
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct AgentIdentity {
    pub runtime_id: RuntimeId,
    pub session_id: SessionId,
    pub agent_instance_id: AgentInstanceId,
}
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct AgentContext {
    pub identity: AgentIdentity,
    pub generation: u64,
    pub agent_id: AgentId,
    pub parent_agent_id: Option<AgentId>,
    pub agent_name: String,
    pub agent_type: String,
    pub system_prompt: String,
    pub extras: AgentExtras,
    pub tool_policy: ToolPolicy,
    pub model: ModelRef,
}
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct RunAgentRequest {
    pub session_id: SessionId,
    pub prompt: Prompt,
    pub agent_options: AgentOptions,
}
impl RunAgentRequest {
    pub fn new(session_id: SessionId, prompt: Prompt, agent_options: AgentOptions) -> Self {
        Self {
            session_id,
            prompt,
            agent_options,
        }
    }
}

/// Process-local run binding. Clones share the instance context and cancellation signal.
#[derive(Clone, Debug)]
pub struct LoopInput {
    pub runtime_id: RuntimeId,
    pub session_id: SessionId,
    pub agent_instance_id: AgentInstanceId,
    pub submission_id: SubmissionId,
    pub run_id: RunId,
    pub prompt: Prompt,
    pub agent_context: Arc<AgentContext>,
    pub cancellation: CancellationToken,
}
impl LoopInput {
    pub fn cancellation_token(&self) -> CancellationToken {
        self.cancellation.clone()
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum RunDisposition {
    Started { run_id: RunId },
    Queued { position: usize },
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunAgentReceipt {
    pub submission_id: SubmissionId,
    pub instance_id: AgentInstanceId,
    pub disposition: RunDisposition,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunReport {
    pub run_id: RunId,
    pub outcome: LoopOutcome,
    pub stop_reason: Option<super::StopReason>,
    pub turn_count: usize,
    pub usage: UsageSummary,
    pub safe_exit: bool,
    pub errors: Vec<super::LoopError>,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum SubmissionOutcome {
    Executed(RunReport),
    CancelledBeforeStart,
    NotProcessed(NotProcessedReason),
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum NotProcessedReason {
    Failed {
        run_id: RunId,
        errors: Vec<super::LoopError>,
    },
    StartFailed,
    Faulted,
    Closing,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubmissionReport {
    pub submission_id: SubmissionId,
    pub run_id: Option<RunId>,
    pub outcome: SubmissionOutcome,
    pub abort_requested: bool,
    pub errors: Vec<AgentError>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum AbortDisposition {
    Accepted,
    AlreadyInterrupting,
    NotRunning,
    StaleRun,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AbortReceipt {
    pub instance_id: AgentInstanceId,
    pub run_id: Option<RunId>,
    pub disposition: AbortDisposition,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum AgentStatus {
    Idle,
    Running,
    Interrupting,
    Faulted,
    Disposing,
    Disposed,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentSnapshot {
    pub identity: AgentIdentity,
    pub status: AgentStatus,
    pub active_run: Option<RunId>,
    pub loop_status: Option<LoopStatus>,
    pub abort_requested: bool,
    pub queued_inputs: usize,
    pub version: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum RuntimeLifecycle {
    Open,
    Closing,
    Closed,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ShutdownMode {
    Graceful,
    AbortActive,
}

#[derive(Clone, Debug)]
pub struct RuntimeConfig {
    pub max_instances: usize,
    pub max_pending_inputs: usize,
    pub creation_timeout: Duration,
    pub drain_timeout: Duration,
    pub outcome_retention: Duration,
    pub outcome_capacity: usize,
    pub default_model: ModelRef,
    pub default_tool_policy: ToolPolicy,
}
impl Default for RuntimeConfig {
    fn default() -> Self {
        Self {
            max_instances: 128,
            max_pending_inputs: 64,
            creation_timeout: Duration::from_secs(30),
            drain_timeout: Duration::from_secs(30),
            outcome_retention: Duration::from_secs(3600),
            outcome_capacity: 1024,
            default_model: ModelRef::new("default", "default"),
            default_tool_policy: ToolPolicy::default(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
pub enum AgentError {
    #[error("invalid agent request")]
    InvalidInput,
    #[error("invalid runtime configuration")]
    ConfigError,
    #[error("agent instance not found")]
    NotFound,
    #[error("agent instance is closing")]
    Closing,
    #[error("agent instance was closed during creation")]
    ClosingDuringCreation,
    #[error("agent instance was disposed")]
    Disposed,
    #[error("runtime is closing or closed")]
    RuntimeClosed,
    #[error("instance limit reached")]
    InstanceLimit,
    #[error("pending input queue full")]
    QueueFull,
    #[error("session preparation timed out")]
    CreationTimeout,
    #[error("session preparation was interrupted")]
    CreationInterrupted,
    #[error("worker task failed")]
    WorkerFaulted,
    #[error("agent instance faulted")]
    InstanceFaulted,
    #[error("loop creation failed")]
    LoopCreateFailed,
    #[error("session service unavailable")]
    SessionUnavailable,
    #[error("session load failed")]
    SessionLoadFailed,
    #[error("session creation failed")]
    SessionCreateFailed,
    #[error("session does not exist")]
    SessionNotFound,
    #[error("agent options conflict")]
    AgentOptionsConflict,
    #[error("stale instance generation")]
    StaleInstance,
    #[error("loop report identity mismatch")]
    StaleReport,
    #[error("worker cleanup timed out")]
    CleanupTimeout,
    #[error("outcome expired")]
    ReportExpired,
    #[error("unknown identity")]
    UnknownId,
    #[error("run cancelled before start")]
    CancelledBeforeStart,
}
impl AgentError {
    /// Stable classification for transport adapters and diagnostics.
    pub fn code(self) -> &'static str {
        match self {
            Self::InvalidInput => "agent.runtime.invalid_input",
            Self::ConfigError => "agent.runtime.config_error",
            Self::NotFound => "agent.runtime.instance_not_found",
            Self::Closing | Self::ClosingDuringCreation => "agent.runtime.instance_closing",
            Self::Disposed => "agent.runtime.disposed",
            Self::RuntimeClosed => "agent.runtime.shutting_down",
            Self::InstanceLimit => "agent.runtime.instance_limit",
            Self::QueueFull => "agent.runtime.queue_full",
            Self::CreationTimeout => "agent.runtime.creation_timeout",
            Self::CreationInterrupted => "agent.runtime.creation_interrupted",
            Self::WorkerFaulted => "agent.runtime.worker_faulted",
            Self::InstanceFaulted => "agent.runtime.instance_faulted",
            Self::LoopCreateFailed => "agent.runtime.loop_create_failed",
            Self::SessionUnavailable => "agent.runtime.session_unavailable",
            Self::SessionLoadFailed => "agent.runtime.session_load_failed",
            Self::SessionCreateFailed => "agent.runtime.session_create_failed",
            Self::SessionNotFound => "agent.runtime.session_not_found",
            Self::AgentOptionsConflict => "agent.runtime.options_conflict",
            Self::StaleInstance => "agent.runtime.stale_instance",
            Self::StaleReport => "agent.runtime.stale_report",
            Self::CleanupTimeout => "agent.runtime.cleanup_timeout",
            Self::ReportExpired => "agent.runtime.report_expired",
            Self::UnknownId => "agent.runtime.unknown_id",
            Self::CancelledBeforeStart => "agent.runtime.cancelled_before_start",
        }
    }
}
impl AgentContext {
    pub fn identity(&self) -> AgentIdentity {
        self.identity.clone()
    }
}
