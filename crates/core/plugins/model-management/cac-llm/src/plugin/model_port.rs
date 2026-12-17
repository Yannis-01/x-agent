//! 发布 agent_kernel.model_port.v1：当前代次目录路由的 ModelPort 适配。
//!
//! 端口提供方先于 agent_kernel 就绪；退役时随代次取消拒绝新调用，
//! 在途分发按真实结果收束（一次性分发与收口状态由准备对象持有）。

use crate::model_port::adapter::ModelInputsResolver;
use crate::model_port::{AdapterOptions, CatalogModelBinder, ModelPortAdapter};
use agent_runtime_contracts::agent_kernel::AgentKernelModelPortService;
use cordis_plugin_sdk::{InjectSpec, Plugin, PluginRunContext, Service};
use model_access_contracts::services::LlmRuntime;
use std::{convert::Infallible, io, sync::Arc};

/// ModelPort 服务发布插件；逻辑归属 cac_llm（一个 L2 一个 crate）。
pub struct ModelPortPlugin;

impl Plugin for ModelPortPlugin {
    type Config = Option<ModelInputsResolver>;
    type Input = Option<ModelInputsResolver>;
    type PrepareError = Infallible;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        AgentKernelModelPortService::NAME
    }

    fn prepare(&self, tools: Self::Config) -> Result<Self::Input, Infallible> {
        Ok(tools)
    }

    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none().optional::<LlmRuntime>()
    }

    async fn apply(&self, context: PluginRunContext, tools: &Self::Input) -> io::Result<()> {
        // Session and recovery APIs are available even if no provider is configured.
        let catalog = context.service_snapshot::<LlmRuntime>().ok();
        let binder = Arc::new(CatalogModelBinder::new(catalog, context.cancellation()));
        let mut adapter = ModelPortAdapter::new(binder, AdapterOptions::default());
        if let Some(tools) = tools {
            adapter = adapter.with_inputs(tools.clone());
        }
        context
            .provide(Arc::new(AgentKernelModelPortService {
                api: Box::new(adapter),
            }))
            .map_err(io::Error::other)?;
        Ok(())
    }
}
