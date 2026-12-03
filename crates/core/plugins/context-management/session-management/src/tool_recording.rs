//! Durable tool data owned by Session/scheduling, never execution credentials.
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::sync::Arc;
use tool_execution_contracts::{ToolExecutionState, ToolInvocationResult, ToolOutcome};

/// The scheduler's stable position, independent of model-generated call IDs.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ToolRecordPosition {
    pub owner_id: String,
    pub workspace_id: String,
    pub session_id: String,
    pub turn_id: String,
    pub slot: u64,
}
impl ToolRecordPosition {
    pub fn key(&self) -> String {
        let bytes = serde_json::to_vec(&(&self.session_id, &self.turn_id, self.slot))
            .expect("data serialization");
        format!("tool-record:{:x}", Sha256::digest(bytes))
    }
    pub fn validate(&self) -> Result<(), ToolRecordingError> {
        if [
            &self.owner_id,
            &self.workspace_id,
            &self.session_id,
            &self.turn_id,
        ]
        .iter()
        .any(|id| id.trim().is_empty() || id.chars().any(char::is_control))
        {
            return Err(ToolRecordingError::Invalid);
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ToolCallRecord {
    pub position: ToolRecordPosition,
    pub turn_version: i64,
    pub agent_id: String,
    pub call_id: String,
    pub tool_name: String,
    pub arguments: Value,
}
impl ToolCallRecord {
    pub fn validate(&self) -> Result<(), ToolRecordingError> {
        self.position.validate()?;
        if self.turn_version < 0
            || self.agent_id.is_empty()
            || self.call_id.is_empty()
            || tool_execution_contracts::ToolName::new(&self.tool_name).is_err()
        {
            return Err(ToolRecordingError::Invalid);
        }
        Ok(())
    }
}

/// Evidence of callback admission/return, not proof of physical effect release.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum RecordedToolExecution {
    NotStarted,
    Returned,
    Unknown,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", deny_unknown_fields)]
pub enum RecordedToolOutcome {
    Completed {
        content: String,
        structured: Option<Value>,
        truncated: bool,
        /// Historical JSON may omit the field. Explicit null/wrong types are
        /// invalid; reading never rewrites its original bytes or digest.
        #[serde(default)]
        is_error: bool,
    },
    Denied {
        reason: String,
        code: Option<String>,
    },
    Error {
        code: String,
        detail: String,
    },
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ToolResultRecord {
    pub execution: RecordedToolExecution,
    pub effective_arguments: Option<Value>,
    pub outcome: RecordedToolOutcome,
}
impl ToolResultRecord {
    /// Rejects outcome payloads that could never have come from a real result.
    pub fn validate(&self) -> Result<(), ToolRecordingError> {
        match &self.outcome {
            RecordedToolOutcome::Denied { reason, code } => {
                if reason.trim().is_empty()
                    || code.as_ref().is_some_and(|code| code.trim().is_empty())
                {
                    return Err(ToolRecordingError::Invalid);
                }
            }
            RecordedToolOutcome::Error { code, detail } => {
                if code.trim().is_empty() || detail.trim().is_empty() {
                    return Err(ToolRecordingError::Invalid);
                }
            }
            RecordedToolOutcome::Completed { .. } => {}
        }
        Ok(())
    }
    /// Copies data after the coordinator verifies original call and opaque caller.
    pub fn from_result(result: &ToolInvocationResult) -> Self {
        use tool_execution_contracts::ToolRuntimeError as E;
        let outcome = match result.outcome() {
            Ok(ToolOutcome::Completed(result)) => RecordedToolOutcome::Completed {
                content: result.content.clone(),
                structured: result.structured.clone(),
                truncated: result.truncated,
                is_error: result.is_error,
            },
            Ok(ToolOutcome::Denied { reason, code }) => RecordedToolOutcome::Denied {
                reason: reason.clone(),
                code: code.clone(),
            },
            Err(error) => {
                let code = match error {
                    E::Access(_) => "access",
                    E::InvalidDefinition { .. } => "invalid_definition",
                    E::Duplicate { .. } => "duplicate",
                    E::NotFound { .. } => "not_found",
                    E::NotVisible { .. } => "not_visible",
                    E::InvalidInput { .. } => "invalid_input",
                    E::Cancelled => "cancelled",
                    E::Timeout => "timeout",
                    E::Execution { .. } => "execution",
                    E::Unavailable => "unavailable",
                    E::InvalidPreparation => "invalid_preparation",
                    E::StaleRegistration { .. } => "stale_registration",
                    E::RecursiveWait => "recursive_wait",
                };
                RecordedToolOutcome::Error {
                    code: code.into(),
                    detail: error.to_string(),
                }
            }
        };
        Self {
            execution: match result.execution() {
                ToolExecutionState::NotStarted => RecordedToolExecution::NotStarted,
                ToolExecutionState::Returned => RecordedToolExecution::Returned,
                ToolExecutionState::Unknown => RecordedToolExecution::Unknown,
            },
            effective_arguments: result.effective_arguments().cloned(),
            outcome,
        }
    }
}

/// Only `result: Some` projects a recorded terminal card. Missing result is
/// unresolved after a restart; it never authorizes re-execution.
#[derive(Clone, Debug, PartialEq)]
pub struct ToolRecordEntry {
    pub call: ToolCallRecord,
    pub result: Option<ToolResultRecord>,
}
#[derive(Clone, Debug, PartialEq)]
pub enum ToolRecordAdmission {
    New,
    Existing(Box<ToolRecordEntry>),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ToolRecordingError {
    #[error("invalid tool recording request")]
    Invalid,
    #[error("tool record, owner, Turn lease or result conflicts")]
    Conflict,
    #[error("tool recording persistence is unavailable")]
    Unavailable,
}

/// Trusted synchronous Session store port. Admission must atomically commit
/// intent before dispatch; only New permits execution. Finish must atomically
/// pair the exact original call with one immutable terminal result, including
/// after caller cancellation. Repeating identical finish is idempotent.
pub trait ToolRecordingStore: Send + Sync + 'static {
    fn record_tool_call(
        &self,
        call: &ToolCallRecord,
    ) -> Result<ToolRecordAdmission, ToolRecordingError>;
    fn record_tool_result(
        &self,
        call: &ToolCallRecord,
        result: &ToolResultRecord,
    ) -> Result<(), ToolRecordingError>;
    fn read_tool_record(
        &self,
        position: &ToolRecordPosition,
    ) -> Result<Option<ToolRecordEntry>, ToolRecordingError>;
}
/// Cordis Service slot for the Session-owned durable tool-recording port.
#[derive(Clone)]
pub struct ToolRecordingStoreService(Arc<dyn ToolRecordingStore>);

impl ToolRecordingStoreService {
    pub fn new(store: impl ToolRecordingStore) -> Self {
        Self(Arc::new(store))
    }
}

impl ToolRecordingStore for ToolRecordingStoreService {
    fn record_tool_call(
        &self,
        call: &ToolCallRecord,
    ) -> Result<ToolRecordAdmission, ToolRecordingError> {
        self.0.record_tool_call(call)
    }
    fn record_tool_result(
        &self,
        call: &ToolCallRecord,
        result: &ToolResultRecord,
    ) -> Result<(), ToolRecordingError> {
        self.0.record_tool_result(call, result)
    }
    fn read_tool_record(
        &self,
        position: &ToolRecordPosition,
    ) -> Result<Option<ToolRecordEntry>, ToolRecordingError> {
        self.0.read_tool_record(position)
    }
}

impl cordis_plugin_sdk::Service for ToolRecordingStoreService {
    const NAME: &'static str = "codeagent.sessions.tool-recording";
}
