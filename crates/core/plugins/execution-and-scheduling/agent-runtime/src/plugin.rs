//! 每次 Cordis 激活拥有独立的 Runtime，撤销发布时由登记在代次上的清理关闭 worker。

mod factory;
mod public_events;

use crate::AgentRuntime;
use agent_runtime_contracts::services::execution_and_scheduling::{
    AgentRecoveryService, AgentRuntimeService,
};
use context_management_contracts::{
    context::service::{ContextService, context_attachments::ContextAttachmentsService},
    session::service::SessionService,
};
use cordis_plugin_sdk::{InjectSpec, Plugin, PluginRunContext};
use core_runtime_services::public_events::PublicEventMappingService;
use model_access_contracts::LlmRuntimeService;
use std::{convert::Infallible, io, sync::Arc};
use tool_execution_contracts::ToolAuthority;
use tool_execution_contracts::ToolRuntimeService;

pub use factory::{Activation, AgentRuntimePlugin};
pub use public_events::mappings as public_event_mappings;
pub(crate) use public_events::{REPLY_PARENT_TAG, parent_for_assistant};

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

    /// 会话上下文与对话消息分别由上下文插件和会话插件提供，两者都是必需依赖；模型是可选服务。
    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none()
            .require::<session_state_contracts::SessionStateService>()
            .require::<ContextService>()
            .optional::<LlmRuntimeService>()
            .optional::<core_runtime_services::llm::profiles::SessionProfiles>()
            .optional::<core_runtime_services::llm::SessionModelRoutes>()
            .require::<SessionService>()
            .optional::<AgentRecoveryService>()
            .optional::<core_runtime_services::event_scopes::EventScopesService>()
            .optional::<PublicEventMappingService>()
            .optional::<ContextAttachmentsService>()
            .optional::<ToolRuntimeService>()
            // 启动方式是进程级事实：宿主发布后 Runtime 把它写进实例上下文与快照。
            .optional::<core_runtime_services::LaunchContextService>()
    }

    /// 只实例化 Runtime 并以契约类型发布到当前 Cordis 上下文；代次清理在 `new` 内登记。
    async fn apply(&self, ctx: PluginRunContext, authority: &Self::Input) -> io::Result<()> {
        let api = AgentRuntime::new(ctx.clone(), authority.clone()).map_err(io::Error::other)?;
        // 传输适配器在场时先登记运行时事件的公开投影，再发布 Runtime；适配器缺席不影响
        // Runtime 本身。
        if let Ok(registry) = ctx.service_snapshot::<PublicEventMappingService>() {
            public_events::register(&ctx, &registry)?;
        }
        ctx.provide(Arc::new(
            agent_runtime_control_contracts::RuntimeSessionControlService {
                api: Box::new(crate::v2::runtime::QueueControl(Arc::clone(
                    api.controller(),
                ))),
            },
        ))
        .map_err(io::Error::other)?;
        ctx.provide(Arc::new(AgentRuntimeService { api: Box::new(api) }))
            .map_err(io::Error::other)?;
        Ok(())
    }
}

/// 由宿主绑定数据目录和所有权锁，服务与执行器分别装卸。
pub struct RecoveryPlugin;
impl Plugin for RecoveryPlugin {
    type Config = (
        Arc<AgentRecoveryService>,
        Arc<core_runtime_services::recovery::WorkspaceReviewService>,
    );
    type Input = Self::Config;
    type PrepareError = Infallible;
    type ApplyError = io::Error;
    fn name(&self) -> &str {
        "agent_runtime.recovery.v1"
    }
    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(config)
    }
    async fn apply(&self, ctx: PluginRunContext, service: &Self::Input) -> io::Result<()> {
        ctx.provide(Arc::clone(&service.1))
            .map_err(io::Error::other)?;
        ctx.provide(Arc::clone(&service.0))
            .map_err(io::Error::other)?;
        Ok(())
    }
}
