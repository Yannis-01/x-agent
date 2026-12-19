//! Cordis adapter of the MCP resource tools.
//!
//! The adapter registers the three tools in one plugin scope, so they appear
//! and disappear together. It holds the registration receipts for as long as
//! the plugin runs; dropping them unregisters the tools.

use codeagent_plugin_tool_runtime::{ToolPresentation, ToolSessionDiscoveryService};
use mcp_contracts::McpService;
use std::{convert::Infallible, sync::Arc};
use tool_execution_contracts::{
    ScopeKey, ToolBodyOutput, ToolCatalog, ToolDefinition, ToolEffect, ToolExecutionMode,
    ToolExecutor, ToolName, ToolOutputDescriptor, ToolRawOutput, ToolRegistration,
    ToolRegistrationOptions, ToolResult, ToolRuntimeError, ToolRuntimeFuture, ToolRuntimeService,
};

/// Registration inputs issued by the composition root.
#[derive(Clone)]
pub struct McpResourcesConfig {
    pub scope: ScopeKey,
    pub registration: ToolRegistrationOptions,
    /// Where binary resource content is written. Without it, binary content
    /// degrades to a text explanation.
    pub blob_directory: Option<std::path::PathBuf>,
    pub storage: Option<Arc<storage_contracts::services::StorageService>>,
}

impl McpResourcesConfig {
    pub fn new(scope: ScopeKey, registration: ToolRegistrationOptions) -> Self {
        Self {
            scope,
            registration,
            blob_directory: None,
            storage: None,
        }
    }

    /// Enable binary persistence through the host's storage service.
    pub fn with_blob_directory(
        mut self,
        storage: Arc<storage_contracts::services::StorageService>,
        directory: impl Into<std::path::PathBuf>,
    ) -> Self {
        self.storage = Some(storage);
        self.blob_directory = Some(directory.into());
        self
    }

    fn blob_sink(&self) -> Option<crate::read::BlobSink> {
        let storage = self.storage.clone()?;
        let directory = self.blob_directory.clone()?;
        Some(crate::read::BlobSink::new(storage, directory))
    }
}

pub struct McpResourcesPlugin;

impl cordis_plugin_sdk::Plugin for McpResourcesPlugin {
    type Config = McpResourcesConfig;
    type Input = McpResourcesConfig;
    type PrepareError = Infallible;
    type ApplyError = ToolRuntimeError;

    fn name(&self) -> &str {
        "codeagent.tool.mcp.resources"
    }

    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(config)
    }

    fn inject(&self, _: &Self::Input) -> cordis_plugin_sdk::InjectSpec {
        cordis_plugin_sdk::InjectSpec::none()
            .require::<ToolRuntimeService>()
            .require::<ToolSessionDiscoveryService>()
            // The MCP side is a separate plugin. Without it there is nothing
            // for these tools to read, so the plugin stays dormant instead of
            // holding the whole assembly Pending.
            .optional::<McpService>()
    }

    async fn apply(
        &self,
        context: cordis_plugin_sdk::PluginRunContext,
        config: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        let runtime = context
            .service_snapshot::<ToolRuntimeService>()
            .map_err(|_| ToolRuntimeError::Unavailable)?;
        let discovery = context
            .service_snapshot::<ToolSessionDiscoveryService>()
            .map_err(|_| ToolRuntimeError::Unavailable)?;
        let Some(mcp) = context
            .service_snapshot::<McpService>()
            .ok()
            .map(|arc| (*arc).clone())
        else {
            return Ok(());
        };
        let owned = register(&runtime, &discovery, config, mcp)?;
        context
            .defer("mcp-resources-registration", move || async move {
                for registration in owned {
                    let _ = registration.unregister();
                }
                Ok::<(), std::convert::Infallible>(())
            })
            .map_err(|_| ToolRuntimeError::Unavailable)?;
        Ok(())
    }
}

/// One registered tool, with the receipt that withdraws it.
pub struct ToolOwned {
    runtime: Arc<ToolRuntimeService>,
    registration: Option<ToolRegistration>,
}

impl ToolOwned {
    fn new(runtime: Arc<ToolRuntimeService>, registration: ToolRegistration) -> Self {
        Self {
            runtime,
            registration: Some(registration),
        }
    }

    pub fn unregister(mut self) -> Result<bool, ToolRuntimeError> {
        match self.registration.take() {
            Some(registration) => match self.runtime.unregister(&registration) {
                Ok(removed) => Ok(removed),
                Err(ToolRuntimeError::Unavailable) => Ok(false),
                Err(error) => Err(error),
            },
            None => Ok(false),
        }
    }
}

impl Drop for ToolOwned {
    fn drop(&mut self) {
        if let Some(registration) = self.registration.take() {
            let _ = self.runtime.unregister(&registration);
        }
    }
}

/// Register all three tools on the given scope.
pub fn register(
    runtime: &ToolRuntimeService,
    discovery: &ToolSessionDiscoveryService,
    config: &McpResourcesConfig,
    mcp: McpService,
) -> Result<Vec<ToolOwned>, ToolRuntimeError> {
    let sink = config.blob_sink();
    // 三个工具都可延迟：开启延迟加载后，模型先经 `ToolSearch` 发现它们再调用。
    let definitions = [
        (
            crate::list::list_definition(mcp.clone())?,
            "list the resources of the connected MCP servers",
        ),
        (
            crate::read::read_definition(mcp.clone(), sink)?,
            "read one resource of a connected MCP server",
        ),
        (
            crate::refresh::refresh_definition(mcp)?,
            "reload the tool list of a connected MCP server",
        ),
    ];
    let runtime = Arc::new(runtime.clone());
    definitions
        .into_iter()
        .map(|(definition, search_hint)| {
            let registration = discovery.register(
                &config.scope,
                definition,
                config.registration.clone(),
                ToolPresentation {
                    search_hint: Some(search_hint.to_owned()),
                    defer_loading: true,
                },
            )?;
            Ok(ToolOwned::new(Arc::clone(&runtime), registration))
        })
        .collect()
}

/// The shared shape of every tool in this plugin.
///
/// Each executor returns a domain value or a runtime error; this descriptor
/// turns a successful value into the JSON text the model sees. A failure is
/// reported as a tool error result rather than an execution exception, so the
/// model can read the reason and correct its next call.
pub fn definition(
    name: &str,
    description: &str,
    input_schema: serde_json::Value,
    _output_schema: serde_json::Value,
    mode: ToolExecutionMode,
    body: Arc<
        dyn Fn(&serde_json::Value) -> ToolRuntimeFuture<'static, serde_json::Value> + Send + Sync,
    >,
) -> Result<ToolDefinition, ToolRuntimeError> {
    let executor: ToolExecutor =
        Arc::new(move |execution: tool_execution_contracts::ToolExecution| {
            let body = Arc::clone(&body);
            Box::pin(async move {
                let value = body(execution.prepared().effective_arguments()).await?;
                Ok(ToolBodyOutput::Produced(ToolRawOutput::new(value)))
            })
        });
    let output: ToolOutputDescriptor = Arc::new(|raw: &ToolRawOutput| {
        let text = match raw.value() {
            serde_json::Value::String(text) => text.clone(),
            other => other.to_string(),
        };
        Ok(ToolResult::text(text))
    });
    Ok(ToolDefinition::new(
        ToolName::new(name)?,
        description,
        input_schema,
        Vec::new(),
        Some(Arc::new(move |_| Ok(mode))),
        executor,
        output,
    )?
    .with_effect(ToolEffect::ReadOnly))
}

mod factory;
pub use factory::{Activation, Factory};
