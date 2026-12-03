//! 每次 Cordis 激活拥有独立的 Runtime，撤销发布时由登记在代次上的清理关闭 worker。

pub use crate::v1::plugin::{Activation, AgentRuntimePlugin};

use crate::{AgentRuntimeController, v2::delegates::SharedModel};
use cordis_plugin_sdk::{InjectSpec, Plugin, PluginRunContext, ResourceError, Service};
use std::{convert::Infallible, io, sync::Arc};

impl Service for AgentRuntimeController {
    const NAME: &'static str = crate::PLUGIN_ID;
}

impl Service for SharedModel {
    /// 宿主模型在本代次服务目录中的稳定名称。
    const NAME: &'static str = "codeagent.agent_runtime.model";
}

/// 把宿主模型发布为本次代次的服务，供 AgentInstance 在创建时解析。
pub struct SharedModelPlugin {
    /// 本次代次提供给所有对话实例的模型适配器。
    model: SharedModel,
}

impl SharedModelPlugin {
    /// 用宿主提供的模型适配器构造发布插件。
    pub fn new(model: SharedModel) -> Self {
        Self { model }
    }
}

impl Plugin for SharedModelPlugin {
    type Config = ();
    type Input = ();
    type PrepareError = Infallible;
    type ApplyError = ResourceError;

    fn name(&self) -> &str {
        SharedModel::NAME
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

    /// 模型可选：宿主未发布时由 Runtime 退回本地占位模型。
    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none().optional::<SharedModel>()
    }

    /// 只实例化 Controller 并发布到当前 Cordis 上下文；代次清理在 `new` 内登记。
    async fn apply(&self, ctx: PluginRunContext, _: &Self::Input) -> io::Result<()> {
        let controller =
            Arc::new(AgentRuntimeController::new(ctx.clone()).map_err(io::Error::other)?);
        ctx.provide(controller).map_err(io::Error::other)?;
        Ok(())
    }
}
