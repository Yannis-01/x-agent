//! 文件型子代理定义目录的 Cordis 适配器。

use crate::{AgentCatalog, SubagentConfig};
use cordis_plugin_sdk::{InjectSpec, Plugin, PluginRunContext, Service};
use std::{convert::Infallible, sync::Arc};
use subagent_management_contracts::{AgentCatalogError, SubagentCatalogService};

pub struct SubagentManagementPlugin;

impl Plugin for SubagentManagementPlugin {
    type Config = SubagentConfig;
    type Input = SubagentConfig;
    type PrepareError = Infallible;
    type ApplyError = AgentCatalogError;

    fn name(&self) -> &str {
        SubagentCatalogService::NAME
    }

    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(config)
    }

    fn inject(&self, _input: &Self::Input) -> InjectSpec {
        // 定义目录不依赖其他服务。读取定义的一方（agent 循环侧）查找这里
        // 发布的服务，依赖方向是单向的。
        InjectSpec::none()
    }

    async fn apply(
        &self,
        context: PluginRunContext,
        config: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        let catalog = Arc::new(SubagentCatalogService::new(AgentCatalog::load(config)));
        context
            .provide(catalog.clone())
            .map(|_| ())
            .map_err(|error| AgentCatalogError::Unavailable(error.to_string()))?;
        // `server.reload`：重新扫描定义目录并报告结果，见 `reload` 模块。
        crate::reload::mount(&context, catalog)?;
        Ok(())
    }
}

mod factory;
pub use factory::{Activation, Factory};
