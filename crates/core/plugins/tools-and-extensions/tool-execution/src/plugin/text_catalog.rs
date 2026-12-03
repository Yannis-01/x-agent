//! 发布标准化工具描述；实现保持在工具插件。

use cordis_plugin_sdk::{InjectSpec, Plugin, PluginRunContext, ResourceError, Service};
use std::{convert::Infallible, sync::Arc};
pub use tool_execution_contracts::services::{
    TEXT_OPERATIONS, TextToolCatalog, TextToolDefinition, text_tool_name,
};

/// 可信本机工具描述由运行时管理，描述本身不授予任何执行权限。
pub struct TextToolCatalogPlugin;

impl Plugin for TextToolCatalogPlugin {
    type Config = ();
    type Input = Arc<TextToolCatalog>;
    type PrepareError = Infallible;
    type ApplyError = ResourceError;

    fn name(&self) -> &str {
        TextToolCatalog::NAME
    }

    fn prepare(&self, (): ()) -> Result<Self::Input, Self::PrepareError> {
        Ok(Arc::new(TextToolCatalog::default()))
    }

    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none()
    }

    async fn apply(
        &self,
        context: PluginRunContext,
        catalog: &Self::Input,
    ) -> Result<(), ResourceError> {
        context.provide(catalog.clone())?;
        Ok(())
    }
}
