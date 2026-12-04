//! Ordinary Grep registration, exact required rewrite and dependency lifecycle.
use crate::{
    GrepEngine, GrepEngineOptions, grep::tool, kia_files::KiaFileInterceptor,
    plugin::SearchRegistration,
};
use cordis_plugin_sdk::{InjectSpec, Plugin, PluginRunContext, ResourceError};
use fs_contracts::FileSystemService;
use std::sync::Arc;
use subprocess_contracts::SubprocessExecutorService;
use tool_execution_contracts::{
    ScopeKey, ToolCatalog, ToolGuard, ToolPolicyId, ToolRegistrationOptions, ToolRuntimeError,
    ToolRuntimeService,
};

/// All policy, route, enable/source and engine configuration is trusted assembly.
#[derive(Clone)]
pub struct GrepConfig {
    pub scope: ScopeKey,
    pub registration: ToolRegistrationOptions,
    pub options: GrepEngineOptions,
    /// The composition root installs the matching rewrite producer on the
    /// shared Runtime and passes its exact receipt here.
    pub required_rewrite: tool_execution_contracts::ToolInputRewriteRegistration,
    /// The composition root installs the matching before policy and passes its
    /// exact policy identity here.
    pub required_before: Vec<ToolPolicyId>,
    pub guards: Vec<ToolGuard>,
    /// Crate-local interception port; the real provider is owned by the
    /// base-service side.
    pub kia: Arc<dyn KiaFileInterceptor>,
}
pub struct GrepPlugin;
#[derive(Debug, thiserror::Error)]
pub enum GrepPluginError {
    #[error(transparent)]
    Dependency(#[from] cordis_plugin_sdk::ServiceLookupError),
    #[error(transparent)]
    Resource(#[from] ResourceError),
    #[error(transparent)]
    Runtime(#[from] ToolRuntimeError),
}
impl Plugin for GrepPlugin {
    type Config = GrepConfig;
    type Input = Self::Config;
    type PrepareError = ToolRuntimeError;
    type ApplyError = GrepPluginError;
    fn name(&self) -> &str {
        "codeagent.tool.grep"
    }
    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        config.options.validate()?;
        if config.options.main_cwd.to_str().is_none() {
            return Err(ToolRuntimeError::InvalidDefinition {
                detail: "Grep requires a trusted UTF-8 cwd".into(),
            });
        }
        Ok(config)
    }
    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none()
            .require::<ToolRuntimeService>()
            .require::<SubprocessExecutorService>()
            .require::<FileSystemService>()
    }
    async fn apply(
        &self,
        context: PluginRunContext,
        config: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        let runtime = context.service_snapshot::<ToolRuntimeService>()?;
        let engine = GrepEngine::new(
            config.options.clone(),
            context.service_snapshot::<SubprocessExecutorService>()?,
            config.kia.clone(),
            context.service_snapshot::<FileSystemService>()?,
        )?;
        let definition = tool::definition(
            engine,
            context.cancellation(),
            config.required_rewrite.clone(),
            config.required_before.clone(),
            config.guards.clone(),
        )?;
        let receipt = runtime.register(&config.scope, definition, config.registration.clone())?;
        let owned = SearchRegistration::new(runtime, receipt);
        context
            .defer(
                "grep-registration",
                move || async move { owned.unregister() },
            )
            .map_err(ResourceError::from)?;
        Ok(())
    }
}
