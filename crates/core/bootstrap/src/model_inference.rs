//! Host wiring for already admitted model calls.

use codeagent_plugin_agent_runtime::v1::agent_loop::TurnModelRuntime;
use codeagent_plugin_cac_llm::{CodecRegistry, ScopedModelRuntime};
use core_contracts::{CallContext, KernelModelRequest};
use model_access_contracts::{inference::LlmRuntimeApi, services::ModelProviderService};

pub(crate) struct BoundTurnRuntime<'a>(pub &'a ModelProviderService);

impl TurnModelRuntime for BoundTurnRuntime<'_> {
    fn bind(
        &self,
        request: &KernelModelRequest<'_>,
        context: CallContext,
    ) -> Box<dyn LlmRuntimeApi + '_> {
        Box::new(ScopedModelRuntime::for_turn(
            self.0,
            request,
            context,
            CodecRegistry::https_builtins(),
            Some(crate::observability::component::observe_model_stream),
        ))
    }
}
