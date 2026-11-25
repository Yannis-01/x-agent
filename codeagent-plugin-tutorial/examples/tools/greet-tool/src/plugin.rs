use cordis_kernel::{ApplyContext, InjectSpec, Plugin, ResourceError};
use std::sync::Arc;

/// Publishes this example's own tool catalog for the active generation.
pub struct GreetToolPlugin;

impl Plugin for GreetToolPlugin {
    type Config = crate::GreetToolConfig;
    type Input = Arc<agent_plugins_tool::ToolCatalog>;
    type PrepareError = agent_plugins_tool::ToolCatalogError;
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

    async fn apply(&self, context: ApplyContext, input: &Self::Input) -> Result<(), ResourceError> {
        context.provide(input.clone())?;
        Ok(())
    }
}
