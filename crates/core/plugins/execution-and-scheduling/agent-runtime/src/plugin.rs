//! 每次 Cordis 激活拥有独立的 Runtime，撤销发布时关闭门禁并等待 worker 退出。
pub use crate::v1::plugin::{Activation, Factory};

use crate::{
    AgentRuntime, DefaultLoopFactory, InMemorySessionDelegate, SharedModel,
    v2::delegates::{DefaultContext, DelayedMockModel, EmptyDelegates},
};
use agent_runtime_contracts::execution_and_scheduling::ShutdownMode;
use cordis_plugin_sdk::{InjectSpec, Plugin, PluginRunContext, Service};
use std::{convert::Infallible, io, sync::Arc};

impl Service for AgentRuntime {
    const NAME: &'static str = crate::PLUGIN_ID;
}

impl Plugin for Factory {
    // Cordis 可以重新激活同一配置，每一代必须创建自己的队列和对话历史。
    type Config = Option<SharedModel>;
    type Input = Option<SharedModel>;
    type PrepareError = Infallible;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        crate::PLUGIN_ID
    }

    fn prepare(&self, model: Self::Config) -> Result<Self::Input, Infallible> {
        Ok(model)
    }

    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none()
    }

    /// 先登记退役操作，再向当前 Cordis 上下文发布服务。
    async fn apply(&self, ctx: PluginRunContext, model: &Self::Input) -> io::Result<()> {
        let runtime = Arc::new(match model {
            Some(model) => AgentRuntime::with_model(Default::default(), model.clone(), ctx.clone())
                .map_err(io::Error::other)?,
            // 未配置模型时仍使用协议一致的本地占位；可用环境变量拉长模型阶段以便手测 abort。
            None => AgentRuntime::new(
                Default::default(),
                DefaultLoopFactory::new(
                    DefaultContext::default(),
                    SharedModel::new(DelayedMockModel),
                    EmptyDelegates,
                ),
                InMemorySessionDelegate::default(),
            )
            .map_err(io::Error::other)?,
        });
        let retiring = Arc::clone(&runtime);
        ctx.defer("join agent runtime workers", move || async move {
            retiring.shutdown(ShutdownMode::AbortActive).await
        })
        .map_err(io::Error::other)?;
        ctx.provide(runtime).map_err(io::Error::other)?;
        Ok(())
    }
}
