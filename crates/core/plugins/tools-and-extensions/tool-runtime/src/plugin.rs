//! 发布启动时装配的工具目录，调用方仍负责冒用防护、审批和副作用授权。

mod after;
pub use after::{ToolAfterPolicyConfig, ToolAfterPolicyPlugin};
mod ask;
pub use ask::{ToolAskHandlerConfig, ToolAskHandlerPlugin};
mod before;
pub use before::{ToolBeforePolicyConfig, ToolBeforePolicyPlugin};
mod execution;
pub use execution::{ToolExecutionExtensionConfig, ToolExecutionExtensionPlugin};
mod guards;
pub use guards::{ToolGuardConfig, ToolGuardPlugin};
mod rewrite;
pub use rewrite::{ToolInputRewriterConfig, ToolInputRewriterPlugin};
mod runtime;
pub use runtime::{ToolRuntimeProviderError, ToolRuntimeProviderPlugin};

mod catalog;
mod discovery;
pub use discovery::{DeferredTool, ToolSessionDiscoveryService};
mod gateway;
mod kernel_tool_port;
mod text_catalog;

pub use kernel_tool_port::{KernelToolPortConfig, KernelToolPortPlugin};

pub use catalog::{ToolCatalogProviderInput, ToolCatalogProviderPlugin};
pub use gateway::{ToolGatewayPlugin, ToolGatewayService};
pub use text_catalog::{
    TEXT_OPERATIONS, TextToolCatalog, TextToolCatalogPlugin, TextToolDefinition, text_tool_name,
};

use crate::ToolCatalog;
use cordis_plugin_sdk::{InjectSpec, Plugin, PluginRunContext, ResourceError, Service};
use std::{convert::Infallible, sync::Arc};

impl Service for ToolCatalog {
    const NAME: &'static str = "codeagent.tool.catalog.text";
}

/// 发布启动时装配的工具目录，调用方仍负责冒用防护、审批和副作用授权。
pub struct ToolCatalogPlugin;

impl Plugin for ToolCatalogPlugin {
    type Config = ToolCatalog;
    type Input = Arc<ToolCatalog>;
    type PrepareError = Infallible;
    type ApplyError = ResourceError;

    fn name(&self) -> &str {
        ToolCatalog::NAME
    }

    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(Arc::new(config))
    }

    fn inject(&self, _input: &Self::Input) -> InjectSpec {
        InjectSpec::none()
    }

    async fn apply(
        &self,
        context: PluginRunContext,
        service: &Self::Input,
    ) -> Result<(), ResourceError> {
        context.provide(service.clone())?;
        Ok(())
    }
}

mod factory;
pub use factory::{Activation, Factory};
