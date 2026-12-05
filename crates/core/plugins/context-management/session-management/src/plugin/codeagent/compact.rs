//! 在当前 Cordis 代次发布 `CompactService`。

use std::convert::Infallible;
use std::sync::Arc;

use context_management_contracts::context::service::ContextService;
use context_management_contracts::session::service::SessionService;
use context_management_contracts::session_management::service::compact::CompactService;
use cordis_plugin_sdk::{InjectSpec, Plugin, PluginRunContext, ResourceError, Service};

use crate::codeagent::compact::Compact;

/// 挂载压缩服务的 Cordis 插件。
pub struct CompactPlugin;

impl Plugin for CompactPlugin {
    type Config = ();
    type Input = ();
    type PrepareError = Infallible;
    type ApplyError = ResourceError;

    fn name(&self) -> &str {
        CompactService::NAME
    }

    fn prepare(&self, (): Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(())
    }

    fn inject(&self, (): &Self::Input) -> InjectSpec {
        // 摘要生成时解析 ContextService；提交边界时写回 SessionService。
        InjectSpec::none()
            .require::<SessionService>()
            .optional::<ContextService>()
    }

    async fn apply(
        &self,
        context: PluginRunContext,
        (): &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        // 使用当前代次的服务视图解析 ContextService。
        let compact = Compact::new(context.clone());
        context.provide(Arc::new(CompactService {
            api: Box::new(compact),
        }))?;
        Ok(())
    }
}
