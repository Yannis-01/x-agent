//! Internal ports for desktop prompt model compatibility.

use agent_runtime_contracts::execution_and_scheduling::{
    AgentError, ModelRef, RunAgentReceipt, RunAgentRequest,
};
use futures_util::future::BoxFuture;
use std::sync::Arc;

/// Run an independent prompt with its own model, including while it waits in the queue.
pub trait PromptModelRuntime: Send + Sync {
    /// Accepts a prompt with `model` bound to this input through queuing and execution.
    fn submit(
        &self,
        request: RunAgentRequest,
        model: ModelRef,
    ) -> BoxFuture<'_, Result<RunAgentReceipt, AgentError>>;
}

/// Cordis service that accepts prompts with an independently selected model.
pub struct PromptModelRuntimeService(pub Arc<dyn PromptModelRuntime>);

impl cordis_rs::Service for PromptModelRuntimeService {
    const NAME: &'static str = "codeagent.agent-runtime.prompt-model";
}

/// Trusted HTTP extension inserted by the host after authenticating a native client.
/// The request's optional model is consumed as a session selection by this adapter.
#[derive(Clone)]
pub struct PromptModelCompatibility(pub Arc<dyn PromptModelAdmission>);

/// Admits native-client prompts using the session's model preference.
pub trait PromptModelAdmission: Send + Sync {
    /// Resolves the model for this input and saves an explicit selection after admission.
    fn submit(
        &self,
        request: RunAgentRequest,
    ) -> BoxFuture<'_, Result<RunAgentReceipt, AgentError>>;
}
