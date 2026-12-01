//! Session preparation and the three replaceable execution services.
use super::{AgentContext, RunId, TurnData, UsageSummary};
use crate::SessionId;
use serde::{Deserialize, Serialize};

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
