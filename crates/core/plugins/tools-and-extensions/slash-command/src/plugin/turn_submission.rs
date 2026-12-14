//! 发布组合根提供的用户轮次提交端口。
//!
//! 接纳协调（幂等回放、排队、模型裁决、凭据作用域）仍由组合根实现；本插件
//! 只负责把宿主构造的 [`UserTurnSubmissionService`] 发布到当前代次，让斜杠
//! 命令的 HTTP 边界能经契约端口提交。

use cordis_plugin_sdk::{InjectSpec, Plugin, PluginRunContext, Service};
use skill_command_contracts::UserTurnSubmissionService;
use std::{convert::Infallible, io, sync::Arc};

/// 把组合根提供的端口实现发布为当前代次的服务。
pub struct TurnSubmissionPublisher;

impl Plugin for TurnSubmissionPublisher {
    type Config = Arc<UserTurnSubmissionService>;
    type Input = Arc<UserTurnSubmissionService>;
    type PrepareError = Infallible;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        UserTurnSubmissionService::NAME
    }

    fn prepare(
        &self,
        service: Arc<UserTurnSubmissionService>,
    ) -> Result<Arc<UserTurnSubmissionService>, Infallible> {
        Ok(service)
    }

    fn inject(&self, _: &Arc<UserTurnSubmissionService>) -> InjectSpec {
        InjectSpec::none()
    }

    async fn apply(
        &self,
        context: PluginRunContext,
        service: &Arc<UserTurnSubmissionService>,
    ) -> io::Result<()> {
        context
            .provide(Arc::clone(service))
            .map_err(io::Error::other)?;
        Ok(())
    }
}
