use serde::{Deserialize, Serialize};
use crate::SessionId;
use super::{AgentContext, LoopInput};
use super::ids::{AgentInstanceId, RunId, RuntimeId, SubmissionId};

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub enum LoopStatus { #[default] Idle, Running, Interrupting, Completed, Stopped, Failed }

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct LoopSnapshot { pub run_id: RunId, pub status: LoopStatus, pub turn_count: u32 }

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[derive(Default)]
pub enum AbortResult { #[default] Accepted, AlreadyCompleted, AlreadyStopping, Rejected }

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct UsageSummary { pub prompt_tokens: u64, pub completion_tokens: u64, pub tool_calls: u32 }

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct TurnSummary { pub turn_id: String, pub succeeded: bool, pub usage: UsageSummary }

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct ContinuationRecord { pub reason: String, pub source: String, pub is_continue: bool }

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct CleanupReport { pub completed: bool, pub safe_to_release: bool, pub errors: Vec<String> }

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum LoopOutcome { Completed, Stopped, Interrupted, Failed }
impl Default for LoopOutcome { fn default() -> Self { Self::Completed } }

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct LoopReport {
    pub runtime_id: RuntimeId,
    pub session_id: SessionId,
    pub agent_instance_id: AgentInstanceId,
    pub submission_id: SubmissionId,
    pub run_id: RunId,
    pub outcome: LoopOutcome,
    pub turns: Vec<TurnSummary>,
    pub usage: UsageSummary,
    pub errors: Vec<String>,
    pub continuation_history: Vec<ContinuationRecord>,
    pub cleanup: CleanupReport,
}
impl LoopReport {
    pub fn completed(runtime_id: RuntimeId, session_id: SessionId, agent_instance_id: AgentInstanceId, submission_id: SubmissionId, run_id: RunId) -> Self {
        Self { runtime_id, session_id, agent_instance_id, submission_id, run_id, outcome: LoopOutcome::Completed, cleanup: CleanupReport { completed: true, safe_to_release: true, errors: Vec::new() }, ..Self::default() }
    }
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct AbortReceipt { pub run_id: RunId, pub result: AbortResult }

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum SessionDelegateError { Unavailable, Failed(String) }
impl std::fmt::Display for SessionDelegateError { fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { write!(f, "{self:?}") } }
impl std::error::Error for SessionDelegateError {}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct SessionQueryInput { pub session_id: SessionId }
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct SessionData { pub session_id: SessionId, pub exists: bool }
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct SessionResumeInput { pub session_id: SessionId, pub prompt: super::Prompt }
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct SessionCreateInput { pub session_id: SessionId, pub prompt: super::Prompt }

#[allow(async_fn_in_trait)]
pub trait SessionDelegate: Send + Sync {
    async fn query_session(&self, input: SessionQueryInput) -> Result<Option<SessionData>, SessionDelegateError>;
    async fn resume_session(&self, input: SessionResumeInput) -> Result<SessionData, SessionDelegateError>;
    async fn create_session(&self, input: SessionCreateInput) -> Result<SessionData, SessionDelegateError>;
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct ContextAssemblyInput { pub run_id: RunId, pub prompt: super::Prompt, pub context: AgentContext }
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct ContextAssemblyOutput { pub messages: Vec<String>, pub usage: UsageSummary }
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum ContextAssemblyError { Cancelled, Failed(String) }

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct ModelRequestInput { pub run_id: RunId, pub messages: Vec<String>, pub context: AgentContext }
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct ModelRequestOutput { pub response: String, pub tool_calls: Vec<String>, pub usage: UsageSummary }
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum ModelRequestError { Cancelled, Failed(String) }

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct ToolExecutionInput { pub run_id: RunId, pub tool_calls: Vec<String> }
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct ToolExecutionOutput { pub results: Vec<String>, pub usage: UsageSummary }
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum ToolExecutionError { Cancelled, Failed(String) }

#[allow(async_fn_in_trait)]
pub trait ContextAssemblyDelegate: Send + Sync { async fn execute_context_assembly(&self, input: ContextAssemblyInput, cancellation: crate::CancellationToken) -> Result<ContextAssemblyOutput, ContextAssemblyError>; }
#[allow(async_fn_in_trait)]
pub trait ModelRequestDelegate: Send + Sync { async fn execute_model_request(&self, input: ModelRequestInput, cancellation: crate::CancellationToken) -> Result<ModelRequestOutput, ModelRequestError>; }
#[allow(async_fn_in_trait)]
pub trait ToolExecutionDelegate: Send + Sync { async fn execute_tool_execution(&self, input: ToolExecutionInput, cancellation: crate::CancellationToken) -> Result<ToolExecutionOutput, ToolExecutionError>; }

#[allow(async_fn_in_trait)]
pub trait LoopHandle: Send {
    async fn run(&mut self) -> LoopReport;
    fn run_id(&self) -> &RunId;
    fn status(&self) -> LoopStatus;
    fn abort(&mut self) -> AbortResult;
}
pub trait LoopFactory: Send + Sync { type Handle: LoopHandle; fn create(&self, input: LoopInput) -> Self::Handle; }



