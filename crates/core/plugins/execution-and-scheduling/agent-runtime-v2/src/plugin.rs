//! 每次 Cordis 激活拥有独立的 Runtime，撤销发布时关闭门禁并等待 worker 退出。
mod factory;
pub(crate) mod v1;
pub use factory::{Activation, Factory};

use crate::{AgentRuntime, SharedModel};
use cordis_plugin_sdk::{InjectSpec, Plugin, PluginRunContext, Service};
use core_contracts::execution_and_scheduling::ShutdownMode;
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
            Some(model) => AgentRuntime::with_model(Default::default(), model.clone())
                .map_err(io::Error::other)?,
            None => AgentRuntime::default(),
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
