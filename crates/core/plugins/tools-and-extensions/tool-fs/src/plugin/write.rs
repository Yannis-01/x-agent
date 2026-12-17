//! The single Write definition: atomic create or version-checked overwrite.
use super::file_registration::FileRegistration;
use crate::{WriteOptions, kia_files::KiaFileInterceptor, write};
use cordis_plugin_sdk::{InjectSpec, Plugin, PluginRunContext, ResourceError};
use fs_contracts::FileSystemService;
use std::sync::{Arc, OnceLock};
use tool_execution_contracts::{
    ScopeKey, ToolCapability, ToolCatalog, ToolInputRewriteRegistration, ToolPolicyId,
    ToolRegistrationOptions, ToolRegistrationReference, ToolRuntimeError, ToolRuntimeService,
};

#[derive(Clone)]
pub struct WriteConfig {
    pub scope: ScopeKey,
    pub registration: ToolRegistrationOptions,
    pub required_capabilities: Vec<ToolCapability>,
    pub options: WriteOptions,
    pub required_rewrite: ToolInputRewriteRegistration,
    pub required_before: ToolPolicyId,
    /// Filled by the adapter once the definition registration receipt exists,
    /// so the before policy can match this exact registration instead of a name.
    pub registration_ref: Arc<OnceLock<ToolRegistrationReference>>,
    pub kia: Arc<dyn KiaFileInterceptor>,
}
/// Registers Write with its required exact rewriter and before policy.
/// The model supplies no version token; overwrite re-reads the target version
/// within this one call and publishes with ReplaceIfVersion.
pub struct WritePlugin;
#[derive(Debug, thiserror::Error)]
pub enum WritePluginError {
    #[error(transparent)]
    Dependency(#[from] cordis_plugin_sdk::ServiceLookupError),
    #[error(transparent)]
    Runtime(#[from] ToolRuntimeError),
    #[error(transparent)]
    Resource(#[from] ResourceError),
}
impl Plugin for WritePlugin {
    type Config = WriteConfig;
    type Input = Self::Config;
    type PrepareError = ToolRuntimeError;
    type ApplyError = WritePluginError;
    fn name(&self) -> &str {
        "codeagent.tool.write"
    }
    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        config.options.validate()?;
        Ok(config)
    }
    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none()
            .require::<ToolRuntimeService>()
            .require::<FileSystemService>()
    }
    async fn apply(
        &self,
        context: PluginRunContext,
        config: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        let runtime = context.service_snapshot::<ToolRuntimeService>()?;
        let fs = context.service_snapshot::<FileSystemService>()?;
        let definition = write::definition(
            Arc::new(config.options.clone()),
            fs.into(),
            config.kia.clone(),
            context.cancellation(),
            // Observations are per FileAccess; only the shared suite can require a prior Read.
            false,
            config.required_capabilities.clone(),
            config.required_rewrite.clone(),
            config.required_before.clone(),
        )?;
        let receipt = runtime.register(&config.scope, definition, config.registration.clone())?;
        let _ = config.registration_ref.set(receipt.reference());
        let owned = FileRegistration::new(runtime, receipt);
        context
            .defer(
                "write-registration",
                move || async move { owned.unregister() },
            )
            .map_err(ResourceError::from)?;
        Ok(())
    }
}
