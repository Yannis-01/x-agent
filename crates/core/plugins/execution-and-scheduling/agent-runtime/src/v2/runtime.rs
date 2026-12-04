//! AgentRuntimeController：插件代次内的单例 Cordis 服务，持有上下文并把业务入口转给调度服务。
//!
//! 分层：`AgentRuntimePlugin` → `AgentRuntimeController`（实现契约）→
//! `AgentRuntimeService`（调度与实例目录）→ `AgentInstance`（单会话执行）。
//! 上下文沿 Controller → Service → Instance 向下游传递。

mod handle;
mod instance;
mod registry;
mod service;
mod session;
mod worker;

use crate::{DefaultLoopFactory, v2::conversation_history::ConversationHistory};
use agent_runtime_contracts::execution_and_scheduling::*;
use agent_runtime_contracts::services::execution_and_scheduling::*;
use cordis_plugin_sdk::PluginRunContext;
use core_contracts::{CancellationToken, SessionId};
use futures_util::future::BoxFuture;
pub use handle::AgentHandle;
use instance::{AgentInstance, AgentInstanceAssembly};
use registry::{AgentEntry, AgentRegistry, AgentRegistryHandle, InstanceAcquisition};
pub use service::AgentRuntimeService;
pub use session::InMemorySessionDelegate;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicU64, Ordering},
};
use tokio::{sync::watch, time::timeout};

/// 单调分配运行时标识，区分同一进程内不同的插件代次。
static NEXT_RUNTIME: AtomicU64 = AtomicU64::new(1);

/// 插件代次内的单例服务。
///
/// 一个 Cordis 上下文对应一个 Controller 和一个调度 Service；Controller 实现
/// `AgentRuntimeApi`，不承载调度状态。代次退役时由 `with_service` 登记的清理动作
/// 收敛所有实例 worker，之后服务引用失效。
pub struct AgentRuntimeController<F: LoopFactory = DefaultLoopFactory, S = InMemorySessionDelegate>
{
    /// 本次插件代次的运行上下文；用于代次身份、清理登记和向下游传递。
    ctx: PluginRunContext,
    /// 注入的调度实现；实例目录与运行限额都由它持有。
    service: Arc<AgentRuntimeService<F, S>>,
}

impl AgentRuntimeController<DefaultLoopFactory, InMemorySessionDelegate> {
    /// 由插件入口调用：建立唯一调度服务并登记代次清理，返回可直接发布的服务对象。
    ///
    /// Loop 通过 `ctx` 查找阶段服务，限额使用默认配置；需要替换执行侧时使用 `with_service` 注入自定义调度服务。
    pub fn new(ctx: PluginRunContext) -> Result<Self, AgentError> {
        let service = Arc::new(AgentRuntimeService::init(ctx.clone())?);
        Self::with_service(ctx, service)
    }
}

impl<F, S> AgentRuntimeController<F, S>
where
    F: LoopFactory + 'static,
    F::Handle: 'static,
    S: SessionDelegate + 'static,
{
    /// 注入调度服务并登记代次清理；`ctx` 与调度服务必须属于同一插件代次。
    pub fn with_service(
        ctx: PluginRunContext,
        service: Arc<AgentRuntimeService<F, S>>,
    ) -> Result<Self, AgentError> {
        let retiring = Arc::clone(&service);
        ctx.defer("join agent runtime workers", move || async move {
            retiring.shutdown(ShutdownMode::AbortActive).await
        })
        .map_err(|_| AgentError::RuntimeClosed)?;
        Ok(Self { ctx, service })
    }

    /// 读取本次代次的运行上下文，供宿主在代次内解析其他服务或核对身份。
    pub fn context(&self) -> &PluginRunContext {
        &self.ctx
    }

    /// 取得内部调度服务；同一代次内共享同一实例目录。
    pub fn service(&self) -> &Arc<AgentRuntimeService<F, S>> {
        &self.service
    }

    /// 只返回已发布实例的控制句柄；创建中的占位不可见。
    ///
    /// 句柄是插件自身的具体类型，不进入 `AgentRuntimeApi` 契约。
    pub fn get(&self, session_id: &SessionId) -> Option<AgentHandle<F::Handle>> {
        self.service.get(session_id)
    }
}

impl<F, S> AgentRuntimeApi for AgentRuntimeController<F, S>
where
    F: LoopFactory + 'static,
    F::Handle: 'static,
    S: SessionDelegate + 'static,
{
    fn run_agent<'a>(
        &'a self,
        request: RunAgentRequest,
    ) -> BoxFuture<'a, Result<RunAgentReceipt, AgentError>> {
        Box::pin(self.service.run_agent(request))
    }
    fn wait_submission<'a>(
        &'a self,
        session_id: &'a SessionId,
        submission_id: &'a SubmissionId,
    ) -> BoxFuture<'a, Result<SubmissionReport, AgentError>> {
        Box::pin(async move {
            let handle = self.get(session_id).ok_or(AgentError::NotFound)?;
            handle.wait(submission_id.clone()).await
        })
    }
    fn status(&self, session_id: &SessionId) -> Result<AgentSnapshot, AgentError> {
        self.service.status(session_id)
    }
    fn list(&self) -> Result<Vec<AgentSnapshot>, AgentError> {
        self.service.list()
    }
    fn abort<'a>(
        &'a self,
        session_id: &'a SessionId,
    ) -> BoxFuture<'a, Result<AbortReceipt, AgentError>> {
        Box::pin(self.service.abort(session_id))
    }
    fn dispose<'a>(&'a self, session_id: &'a SessionId) -> BoxFuture<'a, Result<(), AgentError>> {
        Box::pin(self.service.dispose(session_id))
    }
    fn shutdown<'a>(&'a self, mode: ShutdownMode) -> BoxFuture<'a, Result<(), AgentError>> {
        Box::pin(self.service.shutdown(mode))
    }
    fn lifecycle(&self) -> RuntimeLifecycle {
        self.service.lifecycle()
    }
}
