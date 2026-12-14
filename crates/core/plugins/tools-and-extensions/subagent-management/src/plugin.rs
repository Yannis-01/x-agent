//! 文件型子代理定义目录的 Cordis 适配器。

use crate::{AgentCatalog, SubagentConfig};
use cordis_plugin_sdk::{InjectSpec, Plugin, PluginRunContext, Service};
use core_runtime_services::http_server::HttpServerService;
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
        // 定义目录本身不依赖其他服务。HTTP 服务是可选依赖：存在时登记本
        // 插件的定义管理路由，缺席时只发布目录服务。读取定义的一方
        // （agent 循环侧）查找这里发布的服务，依赖方向是单向的。
        InjectSpec::none()
            .optional::<HttpServerService>()
            // `/context` 的 agent 明细由本域回填：只读目录与计量服务。
            .optional::<context_management_contracts::context::service::ContextTokenMeterService>()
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
        // 路由随本代次登记；登记失败时激活失败，不留下只有部分接口的代次。
        if let Ok(http) = context.service_snapshot::<HttpServerService>() {
            let registrar = http
                .registrar_for(&context)
                .map_err(|error| AgentCatalogError::Unavailable(error.to_string()))?;
            crate::http::register(&context, &registrar, context.context().clone())?;
        }
        // `server.reload`：重新扫描定义目录并报告结果，见 `reload` 模块。
        crate::reload::mount(&context, Arc::clone(&catalog))?;
        // `/context` 的 agent 明细：订阅分析的 waterfall，用本域目录补齐 agents。
        crate::analyze_details::mount(&context, &catalog)
            .map_err(|error| AgentCatalogError::Unavailable(error.to_string()))?;
        Ok(())
    }
}

mod factory;
pub use factory::{Activation, Factory};
