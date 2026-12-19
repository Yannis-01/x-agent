//! Cordis adapter: registers both web tools into the tool runtime and
//! withdraws them when the plugin fiber retires.

mod factory;
pub use factory::{Activation, Factory};

use crate::{fetch_definition, search_definition};
use codeagent_plugin_tool_runtime::{ToolPresentation, ToolSessionDiscoveryService};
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
    #[error("the web plugin generation closed before its search tool could be tracked")]
    GenerationClosed,
}

impl From<cordis_plugin_sdk::GenerationClosed> for ToolWebPluginError {
    fn from(_: cordis_plugin_sdk::GenerationClosed) -> Self {
        Self::GenerationClosed
    }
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
            .require::<ToolSessionDiscoveryService>()
            .require::<WebRuntime>()
    }

    async fn apply(
        &self,
        context: PluginRunContext,
        config: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        let runtime = context.service_snapshot::<ToolRuntimeService>()?;
        let discovery = context.service_snapshot::<ToolSessionDiscoveryService>()?;
        let web = context.service_snapshot::<WebRuntime>()?;
        let fetch = discovery.register(
            &config.scope,
            fetch_definition(Arc::clone(&web))?,
            config.fetch.clone(),
            deferrable("fetch a document from a URL and return its content"),
        )?;
        // Registration receipts never unregister on drop, so the fetch
        // registration is withdrawn explicitly when this fiber retires.
        defer_registration(
            &context,
            "web-fetch-registration",
            Arc::clone(&runtime),
            fetch,
        )?;
        // The search tool follows the seam: it is registered only while a
        // search can be served, so the model never sees a tool that must fail.
        context.spawn_task(track_search(
            Arc::clone(&runtime),
            Arc::clone(&discovery),
            Arc::clone(&web),
            config.scope.clone(),
            config.search.clone(),
        ))?;
        Ok(())
    }
}

/// Both web tools are deferrable: with deferral on, the model finds them
/// through `ToolSearch` before calling them.
fn deferrable(search_hint: &str) -> ToolPresentation {
    ToolPresentation {
        search_hint: Some(search_hint.to_owned()),
        defer_loading: true,
    }
}

/// Register `WebSearch` while search readiness holds, and withdraw it when
/// readiness ends. Readiness is owned by the seam; this task holds no backend
/// knowledge and performs no network access.
async fn track_search(
    runtime: Arc<ToolRuntimeService>,
    discovery: Arc<ToolSessionDiscoveryService>,
    web: Arc<WebRuntime>,
    scope: ScopeKey,
    options: ToolRegistrationOptions,
) {
    let mut ready = web.subscribe_search_ready();
    let mut registration: Option<tool_execution_contracts::ToolRegistration> = None;
    loop {
        if *ready.borrow_and_update() {
            if registration.is_none() {
                // A definition the runtime refuses leaves the tool absent. The
                // next readiness change retries, so a refusal is not permanent.
                if let Ok(definition) = search_definition(Arc::clone(&web)) {
                    if let Ok(receipt) = discovery.register(
                        &scope,
                        definition,
                        options.clone(),
                        deferrable("search the web for pages matching a query"),
                    ) {
                        registration = Some(receipt);
                    }
                }
            }
        } else if let Some(receipt) = registration.take() {
            // A runtime that is already gone took the registry with it.
            let _ = runtime.unregister(&receipt);
        }
        if ready.changed().await.is_err() {
            // The seam retired; any registration left behind retires with it.
            return;
        }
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
