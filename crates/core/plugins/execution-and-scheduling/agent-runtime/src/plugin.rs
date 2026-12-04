//! 每次 Cordis 激活拥有独立的 Runtime，撤销发布时由登记在代次上的清理关闭 worker。

pub use crate::v1::plugin::{Activation, AgentRuntimePlugin};

use crate::AgentRuntime;
use agent_runtime_contracts::services::execution_and_scheduling::AgentRuntimeService;
use context_management_contracts::context::service::ContextService;
use cordis_plugin_sdk::{InjectSpec, Plugin, PluginRunContext, ResourceError, Service};
use model_access_contracts::inference::LlmRuntimeApi;
use std::{convert::Infallible, io, sync::Arc};

/// 宿主发布给 V2 Loop 的模型调用接口。
#[derive(Clone)]
pub struct LlmRuntimeService(pub Arc<dyn LlmRuntimeApi>);

impl Service for LlmRuntimeService {
    const NAME: &'static str = "codeagent.agent-runtime.llm";
}

/// 把宿主模型发布为本次代次的服务，供 Loop 请求模型时查找。
pub struct LlmRuntimePlugin {
    /// 本次代次提供给所有对话实例的模型适配器。
    model: LlmRuntimeService,
}

impl LlmRuntimePlugin {
    /// 用宿主提供的模型适配器构造发布插件。
    pub fn new(model: LlmRuntimeService) -> Self {
        Self { model }
    }
}

impl Plugin for LlmRuntimePlugin {
    type Config = ();
    type Input = ();
    type PrepareError = Infallible;
    type ApplyError = ResourceError;

    fn name(&self) -> &str {
        LlmRuntimeService::NAME
    }

    fn prepare(&self, _: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(())
    }

    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none()
    }

    async fn apply(&self, ctx: PluginRunContext, _: &Self::Input) -> Result<(), Self::ApplyError> {
        ctx.provide(Arc::new(self.model.clone()))?;
        Ok(())
    }
}

impl Plugin for AgentRuntimePlugin {
    // 模型是宿主发布的服务依赖，不再作为插件配置传入；每次激活只装配 Runtime 本身。
    type Config = ();
    type Input = ();
    type PrepareError = Infallible;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        crate::PLUGIN_ID
    }

    fn prepare(&self, _: Self::Config) -> Result<Self::Input, Infallible> {
        Ok(())
    }

    /// 会话上下文由上下文插件提供，缺少它时 Runtime 无法受理任何输入；模型是可选服务。
    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none()
            .require::<ContextService>()
            .optional::<LlmRuntimeService>()
    }

    /// 只实例化 Runtime 并以契约类型发布到当前 Cordis 上下文；代次清理在 `new` 内登记。
    async fn apply(&self, ctx: PluginRunContext, _: &Self::Input) -> io::Result<()> {
        let api = AgentRuntime::new(ctx.clone()).map_err(io::Error::other)?;
        ctx.provide(Arc::new(AgentRuntimeService { api: Box::new(api) }))
            .map_err(io::Error::other)?;
        Ok(())
    }
}
