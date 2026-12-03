//! TODO(contracts): temporary homes for types owned by other plugin units.
//!
//! Context/session contracts need a small set of agent-runtime, model-access,
//! and tool-execution types. Those units have not migrated their own contracts
//! yet, so keep the minimum shapes here and replace them with the real unit
//! contracts when available.

use crate::CancellationToken;
use crate::SessionId;
use crate::TurnId;
use crate::session_management::session::Message;
use cordis_rs::Event;
use serde::{Deserialize, Serialize};

/// TODO(contracts): move to the agent-runtime unit contracts.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct QuerySource(pub String);

/// TODO(contracts): move to the agent-runtime unit contracts.
#[derive(Clone, Debug)]
pub struct ToolUseContext {
    pub cancellation: CancellationToken,
    pub agent_id: Option<String>,
}

/// TODO(contracts): move to the model-access unit contracts.
#[derive(Clone, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(transparent)]
pub struct ModelId(pub String);

/// TODO(contracts): move to the tool-execution unit contracts.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ToolUseId(pub String);

/// TODO(contracts): move to the tool-execution unit contracts.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ToolDefinition {
    pub name: String,
    pub description: String,
    pub parameters: serde_json::Value,
}

impl ToolDefinition {
    pub fn new(
        name: impl Into<String>,
        description: impl Into<String>,
        parameters: serde_json::Value,
    ) -> Self {
        Self {
            name: name.into(),
            description: description.into(),
            parameters,
        }
    }
}

/// TODO(contracts): move to the tool-execution unit contracts.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ToolsContext {
    pub definitions: Vec<ToolDefinition>,
}

/// TODO(contracts): move to the tool-execution unit contracts.
pub trait ToolCatalogApi: Send + Sync {
    fn list_tools(&self, session_id: &crate::SessionId) -> Result<ToolsContext, ToolCatalogError>;
}

/// TODO(contracts): move to the tool-execution unit contracts.
#[derive(Clone, Debug)]
pub enum ToolCatalogError {
    SessionNotFound,
    Unavailable(String),
}

/// TODO(contracts): move to the tool-execution unit contracts.
pub struct ToolCatalogService {
    pub api: Box<dyn ToolCatalogApi>,
}

impl cordis_rs::Service for ToolCatalogService {
    const NAME: &'static str = "codeagent.tool.catalog";
}

// TODO(contracts): move the agentloop lifecycle events to the agent-runtime
// unit contracts once that unit exposes its turn/session event payloads.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SessionStartSource {
    New,
    Resume,
}

#[derive(Clone, Debug)]
pub struct SessionStartPayload {
    pub session_id: SessionId,
    pub source: SessionStartSource,
}

#[derive(Clone, Debug)]
pub struct IdeSelection {
    pub path: String,
    pub selected_text: Option<String>,
}

#[derive(Clone, Debug)]
pub struct QueuedCommand {
    pub id: String,
    pub text: String,
}

#[derive(Clone, Debug)]
pub struct TurnStartPayload {
    pub session_id: SessionId,
    pub turn_id: TurnId,
    pub model: ModelId,
    pub input: String,
    pub tool_use_context: ToolUseContext,
    pub ide_selection: Option<IdeSelection>,
    pub queued_commands: Vec<QueuedCommand>,
    pub messages: Vec<Message>,
    pub query_source: QuerySource,
}

#[derive(Clone, Debug)]
pub struct TurnEndPayload {
    pub session_id: SessionId,
    pub turn_id: TurnId,
    pub model: ModelId,
    pub tool_use_context: ToolUseContext,
    pub messages: Vec<Message>,
    pub query_source: QuerySource,
}

pub struct SessionStartEvent;

impl Event for SessionStartEvent {
    const NAME: &'static str = "session.start";
    type Args = SessionStartPayload;
    type Output = ();
}

pub struct TurnStartEvent;

impl Event for TurnStartEvent {
    const NAME: &'static str = "turn.start";
    type Args = TurnStartPayload;
    type Output = ();
}

pub struct TurnEndEvent;

impl Event for TurnEndEvent {
    const NAME: &'static str = "turn.end";
    type Args = TurnEndPayload;
    type Output = ();
}
