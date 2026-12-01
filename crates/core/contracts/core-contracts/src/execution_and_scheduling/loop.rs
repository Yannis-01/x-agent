use super::ids::{AgentInstanceId, RunId, RuntimeId, SubmissionId};
use super::{AgentContext, LoopInput};
use crate::SessionId;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub enum LoopStatus {
    #[default]
    Idle,
    Running,
    Interrupting,
    Completed,
    Stopped,
    Failed,
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct LoopSnapshot {
    pub run_id: RunId,
    pub status: LoopStatus,
    pub turn_count: u32,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize, Default)]
pub enum AbortResult {
    #[default]
    Accepted,
    AlreadyCompleted,
    AlreadyStopping,
    Rejected,
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct UsageSummary {
    pub model_requests: u32,
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    pub tool_calls: u32,
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct TurnSummary {
    pub turn_id: crate::TurnId,
    pub succeeded: bool,
    pub usage: UsageSummary,
    pub model_submitted: bool,
    pub tools_submitted: u32,
    pub finalize_complete: bool,
    #[serde(default)]
    pub phases: Vec<PhaseRecord>,
    pub stop_reason: Option<StopReason>,
    pub errors: Vec<LoopError>,
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct ContinuationRecord {
    pub turn_id: crate::TurnId,
    pub started_next_turn: bool,
    pub reason: String,
    pub source: String,
    pub is_continue: bool,
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct CleanupReport {
    pub completed: bool,
    pub safe_to_release: bool,
    pub errors: Vec<LoopError>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum LoopOutcome {
    Completed,
    Stopped,
    Interrupted,
    Failed,
}
impl Default for LoopOutcome {
    fn default() -> Self {
        Self::Completed
    }
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct LoopReport {
    pub runtime_id: RuntimeId,
    pub session_id: SessionId,
    pub agent_instance_id: AgentInstanceId,
    pub submission_id: SubmissionId,
    pub run_id: RunId,
    pub outcome: LoopOutcome,
    pub stop_reason: Option<StopReason>,
    pub turns: Vec<TurnSummary>,
    pub usage: UsageSummary,
    pub errors: Vec<LoopError>,
    pub continuation_history: Vec<ContinuationRecord>,
    pub cleanup: CleanupReport,
}
impl LoopReport {
    pub fn completed(
        runtime_id: RuntimeId,
        session_id: SessionId,
        agent_instance_id: AgentInstanceId,
        submission_id: SubmissionId,
        run_id: RunId,
    ) -> Self {
        Self {
            runtime_id,
            session_id,
            agent_instance_id,
            submission_id,
            run_id,
            outcome: LoopOutcome::Completed,
            cleanup: CleanupReport {
                completed: true,
                safe_to_release: true,
                errors: Vec::new(),
            },
            ..Self::default()
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum SessionDelegateError {
    NotFound,
    AlreadyExists,
    Unavailable,
    Failed(String),
}
impl std::fmt::Display for SessionDelegateError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{self:?}")
    }
}
impl std::error::Error for SessionDelegateError {}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct SessionQueryInput {
    pub session_id: SessionId,
}
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct SessionData {
    pub session_id: SessionId,
    pub exists: bool,
    #[serde(default)]
    pub in_memory: bool,
}
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct SessionResumeInput {
    pub session_id: SessionId,
}
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct SessionCreateInput {
    pub session_id: SessionId,
}

pub trait SessionDelegate: Send + Sync {
    fn query_session(
        &self,
        input: SessionQueryInput,
    ) -> impl std::future::Future<Output = Result<Option<SessionData>, SessionDelegateError>> + Send;
    fn resume_session(
        &self,
        input: SessionResumeInput,
    ) -> impl std::future::Future<Output = Result<SessionData, SessionDelegateError>> + Send;
    fn create_session(
        &self,
        input: SessionCreateInput,
    ) -> impl std::future::Future<Output = Result<SessionData, SessionDelegateError>> + Send;
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct ContextAssemblyInput {
    pub run_id: RunId,
    #[serde(default)]
    pub history: Vec<TurnData>,
    pub prompt: super::Prompt,
    pub context: AgentContext,
}
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct ContextAssemblyOutput {
    pub messages: Vec<String>,
    pub usage: UsageSummary,
}
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum ContextAssemblyError {
    Cancelled,
    Failed(String),
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct ModelRequestInput {
    pub run_id: RunId,
    pub messages: Vec<String>,
    pub context: AgentContext,
}
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct ModelRequestOutput {
    #[serde(default)]
    pub submitted: bool,
    #[serde(default)]
    pub usage_unknown: bool,
    pub response: String,
    pub tool_calls: Vec<String>,
    pub usage: UsageSummary,
}
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum ModelRequestError {
    Cancelled,
    ContextLimitExceeded(String),
    Transient(String),
    InvalidRequest(String),
    Failed(String),
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct ToolExecutionInput {
    pub run_id: RunId,
    pub tool_calls: Vec<String>,
}
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct ToolExecutionOutput {
    pub results: Vec<ToolResult>,
    pub usage: UsageSummary,
}
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum ToolExecutionError {
    Cancelled,
    Failed(String),
}

pub trait ContextAssemblyDelegate: Send + Sync {
    fn execute_context_assembly(
        &self,
        input: ContextAssemblyInput,
        cancellation: crate::CancellationToken,
    ) -> impl std::future::Future<Output = Result<ContextAssemblyOutput, ContextAssemblyError>> + Send;
}
pub trait ModelRequestDelegate: Send + Sync {
    fn execute_model_request(
        &self,
        input: ModelRequestInput,
        cancellation: crate::CancellationToken,
    ) -> impl std::future::Future<Output = Result<ModelRequestOutput, ModelRequestFailure>> + Send;
}
pub trait ToolExecutionDelegate: Send + Sync {
    fn execute_tool_execution(
        &self,
        input: ToolExecutionInput,
        cancellation: crate::CancellationToken,
    ) -> impl std::future::Future<Output = Result<ToolExecutionOutput, ToolExecutionError>> + Send;
}

pub trait LoopHandle: Send + Sync {
    fn run(&self) -> impl std::future::Future<Output = LoopReport> + Send;
    fn run_id(&self) -> &RunId;
    fn status(&self) -> LoopStatus;
    fn snapshot(&self) -> LoopSnapshot {
        LoopSnapshot {
            run_id: self.run_id().clone(),
            status: self.status(),
            turn_count: 0,
        }
    }
    fn abort(&self) -> AbortResult;
}
pub trait LoopFactory: Send + Sync {
    type Handle: LoopHandle;
    fn create(&self, input: LoopInput) -> Self::Handle;
    fn try_create(&self, input: LoopInput) -> Result<Self::Handle, String> {
        Ok(self.create(input))
    }
}
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum StopReason {
    MaxTurns,
    MaxTokens,
    MaxToolCalls,
    MaxDuration,
    MaxContinuations,
    UnknownUsage,
    Requested(String),
}
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum ErrorPhase {
    LoopStart,
    TurnStart,
    ContextAssembly,
    ModelRequest,
    ToolExecution,
    Finalize,
    TurnEnd,
    Continuation,
    Cleanup,
    LoopEnd,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum LoopErrorReason {
    HandlerFailed,
    ContextLimitExceeded,
    Transient,
    InvalidRequest,
    Cancelled,
    BeforeHook,
    AfterHook,
    Event,
    FinalizeIncomplete,
    ContinuationFailed,
    CleanupFailed,
    HandleAlreadyStarted,
}
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct LoopError {
    pub turn_id: Option<crate::TurnId>,
    pub phase: ErrorPhase,
    pub reason: LoopErrorReason,
    pub message: String,
    pub retryable: bool,
}
impl std::fmt::Display for LoopError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:?}/{:?}: {}", self.phase, self.reason, self.message)
    }
}
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum Phase {
    ContextAssembly,
    ModelRequest,
    ToolExecution,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum LoopEvent {
    LoopStart,
    TurnStart,
    Before(Phase),
    After(Phase),
    TurnEnd,
    LoopEnd,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum PhaseResult {
    NotExecuted,
    Completed,
    Failed,
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct Continuation {
    pub is_continue: bool,
    pub source: String,
    pub reason: String,
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct LoopLimits {
    pub max_turns: Option<u32>,
    pub max_tokens: Option<u64>,
    pub max_tool_calls: Option<u32>,
    pub max_duration: Option<std::time::Duration>,
    pub max_continuations: Option<u32>,
}

/// The working data is new for each turn. Submission and accounting facts
/// are recorded separately before extensions can change these values.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct TurnData {
    pub messages: Vec<String>,
    pub model_response: String,
    pub tool_calls: Vec<String>,
    pub tool_results: Vec<ToolResult>,
}

impl From<Phase> for ErrorPhase {
    fn from(phase: Phase) -> Self {
        match phase {
            Phase::ContextAssembly => Self::ContextAssembly,
            Phase::ModelRequest => Self::ModelRequest,
            Phase::ToolExecution => Self::ToolExecution,
        }
    }
}
impl From<LoopEvent> for ErrorPhase {
    fn from(event: LoopEvent) -> Self {
        match event {
            LoopEvent::LoopStart => Self::LoopStart,
            LoopEvent::TurnStart => Self::TurnStart,
            LoopEvent::Before(p) | LoopEvent::After(p) => p.into(),
            LoopEvent::TurnEnd => Self::TurnEnd,
            LoopEvent::LoopEnd => Self::LoopEnd,
        }
    }
}
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct PhaseRecord {
    pub phase: Phase,
    pub result: PhaseResult,
    pub skipped: Option<SkipReason>,
}
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum SkipReason {
    Cancelled,
    Stopped(StopReason),
    PriorError(LoopErrorReason),
}
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ModelRequestFailure {
    pub error: ModelRequestError,
    pub submitted: bool,
    pub usage: Option<UsageSummary>,
}
impl ModelRequestFailure {
    pub fn before_submit(error: ModelRequestError) -> Self {
        Self {
            error,
            submitted: false,
            usage: None,
        }
    }
}
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum ToolResult {
    Completed(String),
    Failed(String),
    Rejected(String),
    Cancelled,
    Skipped,
    OutcomeUnknown,
}
