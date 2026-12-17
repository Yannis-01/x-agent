//! Host wiring for catalog-based and already admitted model calls.

use crate::mock_runtime::agent_loop::TurnModelRuntime;
use codeagent_plugin_cac_llm::{CodecRegistry, ScopedModelRuntime, provider_for_turn};
use codeagent_plugin_model_providers::LoopbackModelService;
use core_contracts::{CallContext, KernelModelRequest, ModelRouteScope};
use model_access_contracts::{
    inference::LlmRuntimeApi,
    services::{LlmRuntime, ModelProviderService},
};
use std::sync::Arc;

pub(crate) fn catalog_runtime<'a>(
    catalog: &'a LlmRuntime,
    selector: Option<cordis_rs::ServiceRef<model_selection_contracts::services::ModelSelector>>,
    routes: Option<&'a ModelRouteScope>,
    context: CallContext,
) -> ScopedModelRuntime<'a> {
    ScopedModelRuntime::for_catalog(
        catalog,
        None,
        routes,
        context,
        CodecRegistry::https_builtins(),
    )
    .with_model_selector(selector)
}

pub(crate) struct BoundTurnRuntime<'a> {
    provider: &'a ModelProviderService,
    request_log: Option<cordis_rs::ServiceRef<cac_llm_contracts::services::RequestLog>>,
}

impl<'a> BoundTurnRuntime<'a> {
    pub(crate) fn new(provider: &'a ModelProviderService, state: &crate::ServerState) -> Self {
        Self {
            provider,
            request_log: state.lifecycle_context().and_then(|ctx| ctx.get().ok()),
        }
    }
}

pub(crate) fn bound_loopback_provider(provider: &LoopbackModelService) -> ModelProviderService {
    provider_for_turn(provider.model_ref(), Arc::new(provider.clone()))
}

impl TurnModelRuntime for BoundTurnRuntime<'_> {
    fn bind(
        &self,
        request: &KernelModelRequest<'_>,
        context: CallContext,
    ) -> Box<dyn LlmRuntimeApi + '_> {
        Box::new(
            ScopedModelRuntime::for_turn(
                self.provider,
                request,
                context,
                CodecRegistry::https_builtins(),
                Some(crate::observability::component::observe_model_stream),
            )
            .with_request_log(self.request_log.clone()),
        )
    }
}
