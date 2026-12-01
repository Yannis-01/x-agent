use cordis_rs::{InjectSpec, Plugin, PluginRunContext, ResourceError};
use std::sync::Arc;

/// Publishes this example's own tool catalog for the active generation.
pub struct GreetToolPlugin;

impl Plugin for GreetToolPlugin {
    type Config = crate::GreetToolConfig;
    type Input = Arc<codeagent_plugin_tool_execution::ToolCatalog>;
    type PrepareError = codeagent_plugin_tool_execution::ToolCatalogError;
    type ApplyError = ResourceError;

    fn name(&self) -> &str {
        "tutorial.greet-tool"
    }

    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        crate::greet_tool::greet_tool_catalog(config).map(Arc::new)
    }

    fn inject(&self, _input: &Self::Input) -> InjectSpec {
        InjectSpec::none()
    }

    async fn apply(
        &self,
        context: PluginRunContext,
        input: &Self::Input,
    ) -> Result<(), ResourceError> {
        context.provide(input.clone())?;
        Ok(())
    }
}
