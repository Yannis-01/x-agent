//! The NotebookEdit tool as one Cordis plugin. It installs its rewriter inside
//! this generation through the owned installer, then requires the exact
//! receipt it produced.
use crate::{NotebookEditOptions, notebook};
use codeagent_plugin_tool_runtime::{ToolInputRewriterConfig, ToolInputRewriterPlugin};
use cordis_plugin_sdk::{InjectSpec, Plugin, PluginRunContext, ResourceError};
use fs_contracts::FileSystemService;
use std::sync::Arc;
use tool_execution_contracts::{
    ScopeKey, ToolCatalog, ToolRegistrationOptions, ToolRuntimeError, ToolRuntimeService,
};

/// Trusted assembly of the NotebookEdit tool.
#[derive(Clone)]
pub struct NotebookEditConfig {
    pub scope: ScopeKey,
    pub registration: ToolRegistrationOptions,
    pub options: NotebookEditOptions,
}

/// Registers NotebookEdit on the shared tool runtime and withdraws it on retire.
pub struct NotebookEditPlugin;

#[derive(Debug, thiserror::Error)]
pub enum NotebookEditPluginError {
    #[error(transparent)]
    Dependency(#[from] cordis_plugin_sdk::ServiceLookupError),
    #[error(transparent)]
    Runtime(#[from] ToolRuntimeError),
    #[error(transparent)]
    Installer(#[from] codeagent_plugin_tool_runtime::ToolRuntimeProviderError),
    #[error(transparent)]
    Resource(#[from] ResourceError),
}

impl Plugin for NotebookEditPlugin {
    type Config = NotebookEditConfig;
    type Input = Self::Config;
    type PrepareError = ToolRuntimeError;
    type ApplyError = NotebookEditPluginError;

    fn name(&self) -> &str {
        "codeagent.tool.notebook"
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

        let rewrite = ToolInputRewriterPlugin::install_owned(
            context.clone(),
            &ToolInputRewriterConfig {
                scope: config.scope.clone(),
                priority: 0,
                rewriter: crate::plugin::notebook_edit_rewriter(config.options.clone()),
            },
        )
        .await?;
        let definition = notebook::definition(
            Arc::new(config.options.clone()),
            fs,
            context.cancellation(),
            Vec::new(),
            rewrite,
        )?;
        let receipt = runtime.register(&config.scope, definition, config.registration.clone())?;
        let owned = Registration {
            runtime,
            receipt: Some(receipt),
        };
        context
            .defer("notebook-edit-registration", move || async move {
                owned.unregister()
            })
            .map_err(ResourceError::from)?;
        Ok(())
    }
}

/// Exact registration withdrawal for the NotebookEdit definition.
struct Registration {
    runtime: Arc<ToolRuntimeService>,
    receipt: Option<tool_execution_contracts::ToolRegistration>,
}
impl Registration {
    fn unregister(mut self) -> Result<(), ToolRuntimeError> {
        match self.receipt.take() {
            Some(receipt) => match self.runtime.unregister(&receipt) {
                Ok(_) | Err(ToolRuntimeError::Unavailable) => Ok(()),
                Err(error) => Err(error),
            },
            None => Ok(()),
        }
    }
}
impl Drop for Registration {
    fn drop(&mut self) {
        if let Some(receipt) = self.receipt.take() {
            let _ = self.runtime.unregister(&receipt);
        }
    }
}
