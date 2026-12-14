//! Cordis adapter entry for the `tool_deferred_discovery` L2 plugin.
//!
//! The plugin registers `ToolSearch` and `ExecuteTool` as always-visible tools
//! and never defers them: if either were deferred, the discover-then-execute
//! loop could never start. Both close over the same session ledger and the
//! same typed gateway, so what `ToolSearch` returns is exactly what
//! `ExecuteTool` may forward to.

use crate::ledger::DiscoveryLedger;
use crate::model::EXECUTE_TOOL_SEARCH_HINT;
use crate::tools::{Tools, execute_tool_definition, tool_search_definition};

mod factory;
pub use factory::{Activation, Factory};

use codeagent_plugin_tool_runtime::{ToolPresentation, ToolSessionDiscoveryService};
use cordis_plugin_sdk::{InjectSpec, Plugin, PluginRunContext};
use std::{convert::Infallible, io, sync::Arc};
use tool_execution_contracts::{
    ScopeKey, ToolCatalog, ToolRegistrationOptions, ToolRegistrationOwner, ToolRuntimeError,
    ToolRuntimeService, ToolSourceId,
};

/// Host-issued inputs for registration.
#[derive(Clone)]
pub struct DeferredToolsConfig {
    /// The scope the two tools are registered in, derived from the host authority.
    pub scope: ScopeKey,
    /// Owner of both registrations.
    pub owner: ToolRegistrationOwner,
    /// When false, neither tool is registered (half-closed loops are forbidden).
    pub enabled: bool,
}

impl DeferredToolsConfig {
    pub fn from_authority(authority: &tool_execution_contracts::ToolAuthority) -> Self {
        Self {
            scope: authority.root_scope(),
            owner: ToolRegistrationOwner::new(),
            enabled: true,
        }
    }
}

/// Registers `ToolSearch` and `ExecuteTool` with the Tool Runtime.
pub struct DeferredToolsPlugin;

impl Plugin for DeferredToolsPlugin {
    type Config = DeferredToolsConfig;
    type Input = DeferredToolsConfig;
    type PrepareError = Infallible;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        "codeagent.tool.deferred-discovery"
    }

    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(config)
    }

    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none()
            .require::<ToolRuntimeService>()
            .require::<ToolSessionDiscoveryService>()
            // 延迟工具检索指引段由本域注册：按会话查工具清单，提示词服务与工具目录都是可选依赖。
            .optional::<context_management_contracts::context::service::ContextPromptService>()
            .optional::<context_management_contracts::ToolCatalogService>()
    }

    async fn apply(
        &self,
        context: PluginRunContext,
        config: &Self::Input,
    ) -> Result<(), io::Error> {
        if !config.enabled {
            return Ok(());
        }
        let discovery = context
            .service_snapshot::<ToolSessionDiscoveryService>()
            .map_err(io::Error::other)?;
        let runtime = context
            .service_snapshot::<ToolRuntimeService>()
            .map_err(io::Error::other)?;
        let registrations = register(&discovery, &runtime, config)?;

        // Both registrations live exactly as long as this fiber; the runtime
        // itself unregisters them when the generation is disposed.
        context
            .defer("deferred-discovery-tools", move || async move {
                for registration in &registrations {
                    match runtime.unregister(registration) {
                        Ok(_) | Err(ToolRuntimeError::Unavailable) => {}
                        Err(error) => return Err(error),
                    }
                }
                Ok(())
            })
            .map_err(io::Error::other)?;
        // 提示词段由工具域自己注入：组装器不再接收工具清单，也不反向依赖本插件。
        crate::prompt_section::register(&context).map_err(io::Error::other)?;
        Ok(())
    }
}

/// Construct and register both definitions. Public so tests share the path.
pub fn register(
    discovery: &Arc<ToolSessionDiscoveryService>,
    runtime: &Arc<ToolRuntimeService>,
    config: &DeferredToolsConfig,
) -> io::Result<Vec<tool_execution_contracts::ToolRegistration>> {
    let ledger = Arc::new(DiscoveryLedger::new());
    let tools = Arc::new(Tools {
        discovery: discovery.clone(),
        gateway: runtime.clone(),
        ledger,
    });
    let source = ToolSourceId::new(crate::PLUGIN_ID).map_err(io::Error::other)?;
    let options = ToolRegistrationOptions::new(config.owner.clone(), source);
    let presentation = ToolPresentation {
        search_hint: Some(EXECUTE_TOOL_SEARCH_HINT.to_owned()),
        defer_loading: false,
    };
    let mut registrations = Vec::with_capacity(2);
    let search = tool_search_definition(tools.clone()).map_err(io::Error::other)?;
    registrations.push(
        discovery
            .register(&config.scope, search, options.clone(), presentation.clone())
            .map_err(io::Error::other)?,
    );
    let execute = execute_tool_definition(tools).map_err(io::Error::other)?;
    registrations.push(
        runtime
            .register(&config.scope, execute, options)
            .map_err(io::Error::other)?,
    );
    Ok(registrations)
}
