//! `agent_kernel` 的 Cordis 适配入口（p4：仅 RunStore）。
//!
//! 本代次把内存参考 [`MemoryRunStore`](crate::MemoryRunStore) 发布为
//! `agent_kernel.run_store.v1` 服务；LoopDriver、RecoveryCoordinator 与
//! PolicyService 适配留待 p5。插件不声明上游服务依赖：RunStore 是事实域
//! 所有者，装配即可用；退役时随代次资源一起释放。

mod factory;

use std::convert::Infallible;
use std::sync::Arc;

use agent_runtime_contracts::agent_kernel::AgentKernelRunStoreService;
use cordis_plugin_sdk::{InjectSpec, Plugin, PluginRunContext, ResourceError};

use crate::MemoryRunStore;

pub use factory::{Activation, AgentKernelPlugin};

impl Plugin for AgentKernelPlugin {
    type Config = ();
    type Input = ();
    type PrepareError = Infallible;
    type ApplyError = ResourceError;

    fn name(&self) -> &str {
        crate::PLUGIN_ID
    }

    fn prepare(&self, _config: Self::Config) -> Result<Self::Input, Infallible> {
        Ok(())
    }

    fn inject(&self, _input: &Self::Input) -> InjectSpec {
        InjectSpec::none()
    }

    async fn apply(
        &self,
        ctx: PluginRunContext,
        _input: &Self::Input,
    ) -> Result<(), ResourceError> {
        let store = MemoryRunStore::new();
        ctx.provide(Arc::new(AgentKernelRunStoreService {
            api: Box::new(store),
        }))?;
        Ok(())
    }
}
