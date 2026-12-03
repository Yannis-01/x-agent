//! `session-history` 的 Cordis 适配入口：把 SessionHistory 绑定进 `SessionHistoryService` 并发布到运行代次。
//!
//! 服务类型由共享契约层 `core-services` 定义，本 crate 只负责生命周期：
//! `prepare` 生成运行输入 → `inject` 声明服务依赖 → `apply` 提供服务实例；
//! 调用方只依赖 `core-services` 即可按 `SessionHistoryService::NAME` 解析，不需要依赖本插件。

use std::convert::Infallible;
use std::sync::Arc;

use context_management_contracts::session_management::service::session::SessionHistoryService;
use cordis_plugin_sdk::{InjectSpec, Plugin, PluginRunContext, ResourceError, Service};

use crate::codeagent::session_history::SessionHistory;

impl Plugin for SessionHistory {
    type Config = ();
    type Input = ();
    type PrepareError = Infallible;
    type ApplyError = ResourceError;

    fn name(&self) -> &str {
        SessionHistoryService::NAME
    }

    fn prepare(&self, (): Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(())
    }

    fn inject(&self, _input: &Self::Input) -> InjectSpec {
        // 空实现阶段不依赖其它服务；真实实现按契约补 require::<S>() 。
        InjectSpec::none()
    }

    async fn apply(
        &self,
        context: PluginRunContext,
        _input: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        context.provide(Arc::new(SessionHistoryService {
            api: Box::new(self.clone()),
        }))?;
        Ok(())
    }
}
