//! One typed Runtime service per Cordis generation, with actual owned work.
use crate::{
    ToolRuntimeHost,
    runtime::{checked::CheckedToolRuntime, engine::RuntimeEngine},
};
use cordis_plugin_sdk::{InjectSpec, Plugin, PluginRunContext, ResourceError, Service};
use std::{convert::Infallible, sync::Arc};
use tool_execution_contracts::ToolRuntimeError;
use tool_execution_contracts::ToolRuntimeService;

pub struct ToolRuntimeProviderPlugin;
#[derive(Debug, thiserror::Error)]
pub enum ToolRuntimeProviderError {
    #[error(transparent)]
    Resource(#[from] ResourceError),
    #[error(transparent)]
    Runtime(#[from] ToolRuntimeError),
}
impl Plugin for ToolRuntimeProviderPlugin {
    type Config = Arc<ToolRuntimeHost>;
    type Input = Arc<ToolRuntimeHost>;
    type PrepareError = Infallible;
    type ApplyError = ToolRuntimeProviderError;
    fn name(&self) -> &str {
        ToolRuntimeService::NAME
    }
    fn prepare(&self, host: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(host)
    }
    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none()
    }
    async fn apply(
        &self,
        context: PluginRunContext,
        host: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        let engine = RuntimeEngine::new(
            host.inner.clone(),
            context.cancellation(),
            context.context().clone(),
        );
        let retiring = engine.clone();
        context
            .defer("tool-runtime-owned-calls", move || async move {
                retiring.retire().await
            })
            .map_err(ResourceError::from)?;
        context.provide(Arc::new(
            crate::plugin::discovery::ToolSessionDiscoveryService::new(engine.clone()),
        ))?;
        context.provide(Arc::new(ToolRuntimeService::new(Arc::new(
            CheckedToolRuntime::new(
                host.inner.authority.clone(),
                engine,
                host.inner.diagnostics.recorder.clone(),
            ),
        ))))?;
        Ok(())
    }
}
