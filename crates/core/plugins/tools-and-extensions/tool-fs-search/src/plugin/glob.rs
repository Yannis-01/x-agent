//! Trusted Glob registration and Cordis dependency/generation adaptation.
use crate::{GlobOptions, glob, plugin::SearchRegistration};
use cordis_plugin_sdk::{InjectSpec, Plugin, PluginRunContext, ResourceError};
use std::sync::Arc;
use subprocess_contracts::SubprocessExecutorService;
use tool_execution_contracts::{
    ScopeKey, ToolCatalog, ToolRegistrationOptions, ToolRuntimeError, ToolRuntimeService,
};

/// The host supplies the route, registration/enabling policy, immutable
/// engine options and the rewriter receipt installed by the composition root.
#[derive(Clone)]
pub struct GlobConfig {
    pub scope: ScopeKey,
    pub registration: ToolRegistrationOptions,
    pub options: GlobOptions,
    /// The composition root installs the matching rewrite producer on the
    /// shared Runtime and passes its exact receipt here.
    pub required_rewrite: tool_execution_contracts::ToolInputRewriteRegistration,
}
pub struct GlobPlugin;
#[derive(Debug, thiserror::Error)]
pub enum GlobPluginError {
    #[error(transparent)]
    Dependency(#[from] cordis_plugin_sdk::ServiceLookupError),
    #[error(transparent)]
    Resource(#[from] ResourceError),
    #[error(transparent)]
    Runtime(#[from] ToolRuntimeError),
}
impl Plugin for GlobPlugin {
    type Config = GlobConfig;
    type Input = Self::Config;
    type PrepareError = ToolRuntimeError;
    type ApplyError = GlobPluginError;
    fn name(&self) -> &str {
        "codeagent.tool.glob"
    }
    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        config.options.validate()?;
        Ok(config)
    }
    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none()
            .require::<ToolRuntimeService>()
            .require::<SubprocessExecutorService>()
    }
    async fn apply(
        &self,
        context: PluginRunContext,
        config: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        let runtime = context.service_snapshot::<ToolRuntimeService>()?;
        let subprocess = context.service_snapshot::<SubprocessExecutorService>()?;
        let definition = glob::definition(
            Arc::new(config.options.clone()),
            subprocess,
            context.cancellation(),
            config.required_rewrite.clone(),
        )?;
        let receipt = runtime.register(&config.scope, definition, config.registration.clone())?;
        let owned = SearchRegistration::new(runtime, receipt);
        context
            .defer(
                "glob-registration",
                move || async move { owned.unregister() },
            )
            .map_err(ResourceError::from)?;
        Ok(())
    }
}
