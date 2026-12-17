//! PR-9 替代提供方适配（adapters_and_migration.md 8.1）：把宿主装配好的
//! `AgentRuntimeApi` 实现（kernel 背书 facade）发布到 v2 的同一
//! `AgentRuntimeService` 服务槽。消费方经同槽无改码消费。
//!
//! 本适配只做服务发布与代次清理，不包含 facade 映射逻辑（映射在宿主适配层
//! `core_bootstrap::runtime_facade`）。默认不挂载：opt-in 由宿主启动开关门控，
//! v2 仍是默认提供方（v2 不退役）。

use std::sync::Arc;

use agent_runtime_contracts::execution_and_scheduling::{
    AbortReceipt, AgentError, AgentSnapshot, RunAgentReceipt, RunAgentRequest, RuntimeLifecycle,
    ShutdownMode, SubmissionId, SubmissionReport,
};
use agent_runtime_contracts::services::execution_and_scheduling::{
    AgentRuntimeApi, AgentRuntimeService,
};
use cordis_plugin_sdk::{InjectSpec, Plugin, PluginRunContext, Service};
use core_contracts::SessionId;
use futures_util::future::BoxFuture;

/// 共享 API 转发：把契约调用委托给 `Arc<dyn AgentRuntimeApi>`。
struct SharedApi(Arc<dyn AgentRuntimeApi>);

impl AgentRuntimeApi for SharedApi {
    fn run_agent<'a>(
        &'a self,
        request: RunAgentRequest,
    ) -> BoxFuture<'a, Result<RunAgentReceipt, AgentError>> {
        Box::pin(async move { self.0.run_agent(request).await })
    }
    fn wait_submission<'a>(
        &'a self,
        session_id: &'a SessionId,
        submission_id: &'a SubmissionId,
    ) -> BoxFuture<'a, Result<SubmissionReport, AgentError>> {
        Box::pin(async move { self.0.wait_submission(session_id, submission_id).await })
    }
    fn status(&self, session_id: &SessionId) -> Result<AgentSnapshot, AgentError> {
        self.0.status(session_id)
    }
    fn list(&self) -> Result<Vec<AgentSnapshot>, AgentError> {
        self.0.list()
    }
    fn abort<'a>(
        &'a self,
        session_id: &'a SessionId,
    ) -> BoxFuture<'a, Result<AbortReceipt, AgentError>> {
        Box::pin(async move { self.0.abort(session_id).await })
    }
    fn dispose<'a>(&'a self, session_id: &'a SessionId) -> BoxFuture<'a, Result<(), AgentError>> {
        Box::pin(async move { self.0.dispose(session_id).await })
    }
    fn shutdown<'a>(&'a self, mode: ShutdownMode) -> BoxFuture<'a, Result<(), AgentError>> {
        Box::pin(async move { self.0.shutdown(mode).await })
    }
    fn lifecycle(&self) -> RuntimeLifecycle {
        self.0.lifecycle()
    }
}

/// 替代提供方插件：以同一 `AgentRuntimeService` 槽发布传入的 API 实现。
///
/// 无服务依赖（API 由装配方在挂载前构造）；代次清理关闭受理门禁并按
/// AbortActive 收敛，与 v2 Runtime 的退役口径一致。
pub struct AgentRuntimeProviderPlugin;

/// 服务发布时可选的上下文绑定回调：宿主用它把本代次的运行上下文交给 API 实现
/// （例如发布领域事件）。回调在 provide 之前调用，不得失败。
pub type ContextBinder = Arc<dyn Fn(&PluginRunContext) + Send + Sync>;

impl Plugin for AgentRuntimeProviderPlugin {
    type Config = (Arc<dyn AgentRuntimeApi>, Option<ContextBinder>);
    type Input = (Arc<dyn AgentRuntimeApi>, Option<ContextBinder>);
    type PrepareError = std::convert::Infallible;
    type ApplyError = std::io::Error;

    fn name(&self) -> &str {
        AgentRuntimeService::NAME
    }

    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(config)
    }

    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none()
    }

    async fn apply(
        &self,
        ctx: PluginRunContext,
        (api, binder): &Self::Input,
    ) -> std::io::Result<()> {
        if let Some(binder) = binder {
            binder(&ctx);
        }
        let retiring = SharedApi(Arc::clone(api));
        ctx.defer(
            "close alternate agent runtime provider",
            move || async move { retiring.shutdown(ShutdownMode::AbortActive).await },
        )
        .map_err(std::io::Error::other)?;
        ctx.provide(Arc::new(AgentRuntimeService {
            api: Box::new(SharedApi(Arc::clone(api))),
        }))
        .map_err(std::io::Error::other)?;
        Ok(())
    }
}
