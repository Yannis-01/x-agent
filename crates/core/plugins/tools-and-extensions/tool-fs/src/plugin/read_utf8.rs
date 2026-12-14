//! Text Read assembly over the shared Runtime, canonical FS and injected KIA.
use super::file_registration::FileRegistration;
use crate::{ReadUtf8Options, kia_files::KiaFileInterceptor, read_utf8};
use cordis_plugin_sdk::{InjectSpec, Plugin, PluginRunContext, ResourceError};
use fs_contracts::FileSystemService;
use std::sync::{Arc, OnceLock};
use tool_execution_contracts::{
    ScopeKey, ToolCapability, ToolCatalog, ToolInputRewriteRegistration, ToolPolicyId,
    ToolRegistrationOptions, ToolRegistrationReference, ToolRuntimeError, ToolRuntimeService,
};

#[derive(Clone)]
pub struct ReadUtf8Config {
    pub scope: ScopeKey,
    pub registration: ToolRegistrationOptions,
    pub required_capabilities: Vec<ToolCapability>,
    pub options: ReadUtf8Options,
    /// The composition root installs the matching rewrite producer on the
    /// shared Runtime and passes its exact receipt here.
    pub required_rewrite: ToolInputRewriteRegistration,
    /// The composition root installs the matching before policy and passes its
    /// exact policy identity here.
    pub required_before: ToolPolicyId,
    /// Filled by the adapter once the definition registration receipt exists,
    /// so the before policy can match this exact registration instead of a name.
    pub registration_ref: Arc<OnceLock<ToolRegistrationReference>>,
    pub kia: Arc<dyn KiaFileInterceptor>,
}
pub struct ReadUtf8Plugin;
#[derive(Debug, thiserror::Error)]
pub enum ReadUtf8PluginError {
    #[error(transparent)]
    Dependency(#[from] cordis_plugin_sdk::ServiceLookupError),
    #[error(transparent)]
    Runtime(#[from] ToolRuntimeError),
    #[error(transparent)]
    Resource(#[from] ResourceError),
}
impl Plugin for ReadUtf8Plugin {
    type Config = ReadUtf8Config;
    type Input = Self::Config;
    type PrepareError = ToolRuntimeError;
    type ApplyError = ReadUtf8PluginError;
    fn name(&self) -> &str {
        "codeagent.tool.read.utf8"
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
        let definition = read_utf8::definition(
            Arc::new(config.options.clone()),
            fs,
            config.kia.clone(),
            context.cancellation(),
            None,
            config.required_capabilities.clone(),
            config.required_rewrite.clone(),
            config.required_before.clone(),
        )?;
        let receipt = runtime.register(&config.scope, definition, config.registration.clone())?;
        let _ = config.registration_ref.set(receipt.reference());
        let owned = FileRegistration::new(runtime, receipt);
        context
            .defer("read-utf8-registration", move || async move {
                owned.unregister()
            })
            .map_err(ResourceError::from)?;
        Ok(())
    }
}
