use serde::{Deserialize, Serialize};
use crate::SessionId;
use super::ids::{AgentId, AgentInstanceId, RuntimeId};

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct Attachment {
    pub name: String,
    pub media_type: Option<String>,
    pub content: Vec<u8>,
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct Prompt {
    pub text: String,
    pub attachments: Vec<Attachment>,
}
impl Prompt {
    pub fn text(text: impl Into<String>) -> Self { Self { text: text.into(), attachments: Vec::new() } }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum ToolPolicy { Allow, Deny, AllowList(Vec<String>) }
impl Default for ToolPolicy { fn default() -> Self { Self::Allow } }

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct ModelRef { pub provider: String, pub model: String }
impl ModelRef { pub fn new(provider: impl Into<String>, model: impl Into<String>) -> Self { Self { provider: provider.into(), model: model.into() } } }

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct AgentExtras { pub values: std::collections::BTreeMap<String, String> }

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct AgentOptions {
    pub agent_id: AgentId,
    pub name: String,
    pub tool_policy: ToolPolicy,
    pub model: Option<ModelRef>,
    pub extras: AgentExtras,
}
impl AgentOptions {
    pub fn new(agent_id: AgentId, name: impl Into<String>) -> Self { Self { agent_id, name: name.into(), tool_policy: ToolPolicy::default(), model: None, extras: AgentExtras::default() } }
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct AgentContext {
    pub agent_instance_id: AgentInstanceId,
    pub generation: u64,
    pub agent_id: AgentId,
    pub system_prompt: Option<String>,
    pub tool_policy: ToolPolicy,
    pub model: Option<ModelRef>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct RunAgentRequest { pub session_id: SessionId, pub prompt: Prompt, pub agent_options: AgentOptions }
impl RunAgentRequest { pub fn new(session_id: SessionId, prompt: Prompt, agent_options: AgentOptions) -> Self { Self { session_id, prompt, agent_options } } }

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct LoopInput {
    pub runtime_id: RuntimeId,
    pub session_id: SessionId,
    pub agent_instance_id: AgentInstanceId,
    pub submission_id: super::ids::SubmissionId,
    pub run_id: super::ids::RunId,
    pub agent_context: AgentContext,
    #[serde(skip)]
    pub cancellation: crate::CancellationToken,
}
impl LoopInput { pub fn cancellation_token(&self) -> crate::CancellationToken { self.cancellation.clone() } }

