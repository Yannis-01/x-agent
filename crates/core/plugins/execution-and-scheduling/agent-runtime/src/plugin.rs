//! 每次 Cordis 激活拥有独立的 Runtime，撤销发布时由登记在代次上的清理关闭 worker。

pub use crate::v1::plugin::{Activation, AgentRuntimePlugin};

use crate::AgentRuntime;
use agent_runtime_contracts::services::execution_and_scheduling::AgentRuntimeService;
use context_management_contracts::{
    context::service::{ContextService, context_attachments::ContextAttachmentsService},
    session::service::SessionService,
};
use cordis_plugin_sdk::{InjectSpec, Plugin, PluginRunContext};
use model_access_contracts::LlmRuntimeService;
use std::{convert::Infallible, io, sync::Arc};
use tool_execution_contracts::ToolAuthority;
use tool_execution_contracts::ToolRuntimeService;

/// 宿主发布给 V2 Loop 的模型调用接口。
impl Plugin for AgentRuntimePlugin {
    // 模型是宿主发布的服务依赖，不再作为插件配置传入；工具权限签发者由宿主交给 Runtime。
    type Config = Option<Arc<ToolAuthority>>;
    type Input = Option<Arc<ToolAuthority>>;
    type PrepareError = Infallible;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        crate::PLUGIN_ID
    }

    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Infallible> {
        Ok(config)
    }

    /// 会话上下文由上下文插件提供，缺少它时 Runtime 无法受理任何输入；模型是可选服务。
    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none()
            .require::<ContextService>()
            .optional::<LlmRuntimeService>()
            .optional::<SessionService>()
            .optional::<core_runtime_services::event_scopes::EventScopesService>()
            // 公开协议由宿主投影，运行时不恢复已移除的 wire 事件生成器。
            .optional::<core_runtime_services::runtime_public_events::RuntimePublicEvents>()
            .optional::<ContextAttachmentsService>()
            .optional::<ToolRuntimeService>()
            // 启动方式是进程级事实：宿主发布后 Runtime 把它写进实例上下文与快照。
            .optional::<core_runtime_services::LaunchContextService>()
    }

    /// 只实例化 Runtime 并以契约类型发布到当前 Cordis 上下文；代次清理在 `new` 内登记。
    async fn apply(&self, ctx: PluginRunContext, authority: &Self::Input) -> io::Result<()> {
        let api = AgentRuntime::new(ctx.clone(), authority.clone()).map_err(io::Error::other)?;
        ctx.provide(Arc::new(AgentRuntimeService { api: Box::new(api) }))
            .map_err(io::Error::other)?;
        Ok(())
    }
}
