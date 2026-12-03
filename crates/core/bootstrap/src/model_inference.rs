//! Host wiring for catalog-based and already admitted model calls.

use codeagent_plugin_agent_runtime::v1::agent_loop::TurnModelRuntime;
use codeagent_plugin_cac_llm::{CodecRegistry, HttpsCodecRegistry, ScopedModelRuntime};
use core_contracts::{CallContext, KernelModelRequest, ModelRouteScope};
use model_access_contracts::{
    ModelSelectionBackend,
    inference::LlmRuntimeApi,
    services::{LlmRuntime, ModelProviderService},
};

const CODECS: CodecRegistry = CodecRegistry {
    contains: |profile| HttpsCodecRegistry::builtins().contains(profile),
    register: |profile, codec| HttpsCodecRegistry::builtins().register_native(profile, codec),
};

pub(crate) fn catalog_runtime<'a>(
    catalog: &'a LlmRuntime,
    selector: Option<&'a dyn ModelSelectionBackend>,
    routes: Option<&'a ModelRouteScope>,
    context: CallContext,
) -> ScopedModelRuntime<'a> {
    ScopedModelRuntime::for_catalog(catalog, selector, routes, context, CODECS)
}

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
            CODECS,
            Some(crate::observability::component::observe_model_stream),
        ))
    }
}
