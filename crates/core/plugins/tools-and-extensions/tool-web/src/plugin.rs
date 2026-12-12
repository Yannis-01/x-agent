//! Cordis adapter: registers both web tools into the tool runtime and
//! withdraws them when the plugin fiber retires.

mod factory;
pub use factory::{Activation, Factory};

use crate::{fetch_definition, search_definition};
use cordis_plugin_sdk::{InjectSpec, Plugin, PluginRunContext, ResourceError};
use std::{convert::Infallible, sync::Arc};
use tool_execution_contracts::{
    ScopeKey, ToolCatalog, ToolRegistrationOptions, ToolRuntimeError, ToolRuntimeService,
};
use web_contracts::WebRuntime;

/// Trusted host-supplied assembly of the web tools.
#[derive(Clone)]
pub struct ToolWebConfig {
    pub scope: ScopeKey,
    pub fetch: ToolRegistrationOptions,
    pub search: ToolRegistrationOptions,
}

pub struct ToolWebPlugin;

#[derive(Debug, thiserror::Error)]
pub enum ToolWebPluginError {
    #[error(transparent)]
    Dependency(#[from] cordis_plugin_sdk::ServiceLookupError),
    #[error(transparent)]
    Runtime(#[from] ToolRuntimeError),
    #[error(transparent)]
    Resource(#[from] ResourceError),
}

impl Plugin for ToolWebPlugin {
    type Config = ToolWebConfig;
    type Input = Self::Config;
    type PrepareError = Infallible;
    type ApplyError = ToolWebPluginError;

    fn name(&self) -> &str {
        "codeagent.tool.web"
    }

    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(config)
    }

    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none()
            .require::<ToolRuntimeService>()
            .require::<WebRuntime>()
    }

    async fn apply(
        &self,
        context: PluginRunContext,
        config: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        let runtime = context.service_snapshot::<ToolRuntimeService>()?;
        let web = context.service_snapshot::<WebRuntime>()?;
        let fetch = runtime.register(
            &config.scope,
            fetch_definition(Arc::clone(&web))?,
            config.fetch.clone(),
        )?;
        let search = runtime.register(
            &config.scope,
            search_definition(Arc::clone(&web))?,
            config.search.clone(),
        )?;
        // Registration receipts never unregister on drop, so each one is
        // withdrawn explicitly when this fiber retires.
        defer_registration(
            &context,
            "web-fetch-registration",
            Arc::clone(&runtime),
            fetch,
        )?;
        defer_registration(
            &context,
            "web-search-registration",
            Arc::clone(&runtime),
            search,
        )?;
        Ok(())
    }
}

fn defer_registration(
    context: &PluginRunContext,
    label: &str,
    runtime: Arc<ToolRuntimeService>,
    receipt: tool_execution_contracts::ToolRegistration,
) -> Result<(), ToolWebPluginError> {
    context
        .defer(label.to_owned(), move || async move {
            // A runtime that is already gone took the registry with it.
            let _ = runtime.unregister(&receipt);
            Ok::<(), std::convert::Infallible>(())
        })
        .map_err(ResourceError::from)?;
    Ok(())
}
