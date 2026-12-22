//! AgentRuntime：插件代次内的 Runtime 实现，持有上下文并把业务入口转给调度服务。
//!
//! 分层：`AgentRuntimePlugin` → `AgentRuntime`（实现契约）→
//! `AgentRuntimeController`（调度与实例注册表）→ `AgentInstance`（单会话执行）。
//! 上下文沿 Runtime → Controller → Instance 向下游传递。

mod admission;
mod controller;
mod events;
pub use events::{AgentFailedEvent, AgentIdleEvent};
mod acceptance;
mod confirmation;
mod handle;
mod instance;
mod lineage;
mod permission_wait;
mod queue_api;
mod registry;
mod session_work;
pub use confirmation::{InputObserver, RuntimeLoopFactory};
pub mod state;
mod task_notification;

mod worker;

use crate::{
    DefaultLoopFactory,
    v2::{
        queue::{QueueKind, steering},
        session_context::session_context,
    },
};
use agent_runtime_contracts::execution_and_scheduling::*;
use agent_runtime_contracts::services::execution_and_scheduling::*;
use context_management_contracts::context::service::ContextService;
use context_management_contracts::session::service::session::events::SessionClosedEvent;
use context_management_contracts::session::session::events::SessionClosedPayload;
use context_management_contracts::{EventEnvelope, SessionEventEnvelope};
pub use controller::AgentRuntimeController;
pub(crate) mod recovery;
use cordis_plugin_sdk::PluginRunContext;
use cordis_plugin_sdk::{Listener, ListenerOptions};
use core_contracts::{CancellationToken, SessionId};
use futures_util::future::BoxFuture;
pub use handle::AgentHandle;
use instance::{AgentInstance, AgentInstanceAssembly};
use registry::{AgentRegistry, AgentRegistryHandle, InstanceAcquisition};
use std::sync::{
    Arc, LazyLock, Mutex,
    atomic::{AtomicU64, Ordering},
};
use std::time::{SystemTime, UNIX_EPOCH};
use tokio::{sync::watch, time::timeout};
use tool_execution_contracts::ToolAuthority;

/// 单调分配运行时标识，区分同一进程内不同的插件代次。
///
/// 起点取自进程启动时刻：受理编号会成为会话消息的标识并随会话持久化，从 1 起数会让重启后
/// 恢复的会话出现与旧消息相同的标识。
static NEXT_RUNTIME: LazyLock<AtomicU64> = LazyLock::new(|| AtomicU64::new(initial_runtime_id()));

/// 折叠成 [`AgentError::SessionUnavailable`] 之前的统一诊断入口：留下固定文案与稳定原因。
///
/// 该错误码是运行时对「本次输入拿不到它需要的服务或会话」的兜底分类，本身不携带原因：
/// 调用方（子代理派发、会话控制器）只拿得到稳定错误码，运行时的滚动日志是定位
/// 「为什么不可用」的唯一入口。所有产生点都必须经过这里，否则失败原因没有任何痕迹。
///
/// 属性只放标识与稳定原因，不放提示词、模型响应、工具参数、文件内容或本机路径。
pub(super) fn session_unavailable(session_id: &SessionId, reason: &'static str) -> AgentError {
    agent_telemetry::event!(
        Warn,
        "session_unavailable",
        session_id = session_id.as_str()
    );
    tracing::warn!(
        target: crate::LOG_TARGET,
        session_id = session_id.as_str(),
        reason,
        "session_unavailable"
    );
    AgentError::SessionUnavailable
}

/// 同 [`session_unavailable`]，额外记录一个上游失败对象。
///
/// `error` 只用于框架查找／服务调用／恢复端口这几类错误：它们的 `Debug` 只含服务名
/// 与稳定枚举名，不含请求正文。
pub(super) fn session_unavailable_caused(
    session_id: &SessionId,
    reason: &'static str,
    error: &dyn std::fmt::Debug,
) -> AgentError {
    agent_telemetry::event!(
        Warn,
        "session_unavailable",
        session_id = session_id.as_str()
    );
    tracing::warn!(
        target: crate::LOG_TARGET,
        session_id = session_id.as_str(),
        reason,
        error = ?error,
        "session_unavailable"
    );
    AgentError::SessionUnavailable
}

/// 插件代次内的单例 Runtime。
///
/// 一个 Cordis 上下文对应一个 Runtime 和一个调度 Controller；Runtime 实现
/// `AgentRuntimeApi`，不承载调度状态。代次退役时由 `with_controller` 登记的清理动作
/// 收敛所有实例 worker，之后服务引用失效。
pub struct AgentRuntime<F: LoopFactory = DefaultLoopFactory>
where
    F::Handle: 'static,
{
    /// 本次插件代次的运行上下文；用于代次身份、清理登记和向下游传递。
    ctx: PluginRunContext,
    /// 注入的调度实现；实例注册表与运行限额都由它持有。
    controller: Arc<AgentRuntimeController<F>>,
}

impl AgentRuntime<DefaultLoopFactory> {
    /// 由插件入口调用：建立唯一调度服务并登记代次清理，返回可发布到 Cordis 的 Runtime。
    ///
    /// Loop 通过 `ctx` 查找阶段服务，限额使用默认配置；需要替换执行侧时使用 `with_controller` 注入自定义调度服务。
    pub fn new(
        ctx: PluginRunContext,
        tool_authority: Option<Arc<ToolAuthority>>,
    ) -> Result<Self, AgentError> {
        let controller = Arc::new(AgentRuntimeController::with_low_footprint_config(
            ctx.clone(),
            tool_authority,
        )?);
        Self::with_controller(ctx, controller)
    }
}

impl<F> AgentRuntime<F>
where
    F: LoopFactory + 'static,
    F::Handle: 'static,
{
    /// 注入调度器并登记代次清理；`ctx` 与调度器必须属于同一插件代次。
    pub fn with_controller(
        ctx: PluginRunContext,
        controller: Arc<AgentRuntimeController<F>>,
    ) -> Result<Self, AgentError> {
        let retiring = Arc::clone(&controller);
        ctx.defer("join agent runtime workers", move || async move {
            retiring.shutdown(ShutdownMode::AbortActive).await
        })
        .map_err(|_| AgentError::RuntimeClosed)?;
        // 插队输入经附件收集 waterfall 注入：监听器属于本代次的 Cordis 上下文，
        // 随代次撤销一起释放。出队留在 Runtime 侧——按会话找到实例并取走插队输入；
        // 附件的序列化与会话写入由上下文插件的注入入口统一完成。
        let directory = controller.directory();
        steering::listener::register(ctx.clone(), move |session_id, turn_id| {
            let instance = {
                let registry = directory.lock().unwrap();
                registry.entries.get(session_id).cloned()
            };
            instance
                .map(|instance| instance.take_steer_inputs(turn_id))
                .unwrap_or_default()
        })?;
        steering::serializer::register(&ctx)?;
        let closed = Arc::clone(&controller);
        ctx.on(Listener::<SessionClosedEvent>::new(
            move |_, envelope: EventEnvelope<SessionClosedPayload>| {
                let closed = Arc::clone(&closed);
                let session_id = envelope.session_id();
                async move {
                    if let Err(error) = closed.dispose(&session_id).await {
                        agent_telemetry::event!(
                            Warn,
                            "session_closed_runtime_instance_dispose_failed",
                            session_id = session_id.as_str(),
                        );
                        tracing::warn!(
                            target: crate::LOG_TARGET,
                            session_id = session_id.as_str(),
                            error = ?error,
                            "session_closed_runtime_instance_dispose_failed"
                        );
                    }
                    Ok(())
                }
            },
        )
        .options(ListenerOptions::global()))
            .map_err(|_| AgentError::RuntimeClosed)?;
        Ok(Self { ctx, controller })
    }

    /// 读取本次代次的运行上下文，供宿主在代次内解析其他服务或核对身份。
    pub fn context(&self) -> &PluginRunContext {
        &self.ctx
    }

    /// 取得内部调度服务；同一代次内共享同一实例注册表。
    pub fn controller(&self) -> &Arc<AgentRuntimeController<F>> {
        &self.controller
    }

    /// 只返回已发布实例的控制句柄；创建中的占位不可见。
    ///
    /// 句柄是插件自身的具体类型，不进入 `AgentRuntimeApi` 契约。
    pub fn get(&self, session_id: &SessionId) -> Option<AgentHandle<F::Handle>> {
        self.controller.get(session_id)
    }
}

impl<F> AgentRuntimeApi for AgentRuntime<F>
where
    F: LoopFactory + 'static,
    F::Handle: 'static,
{
    fn run_agent<'a>(
        &'a self,
        request: RunAgentRequest,
    ) -> BoxFuture<'a, Result<RunAgentReceipt, AgentError>> {
        Box::pin(self.controller.run_agent(request))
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
        self.controller.status(session_id)
    }
    fn list(&self) -> Result<Vec<AgentSnapshot>, AgentError> {
        self.controller.list()
    }
    fn abort<'a>(
        &'a self,
        session_id: &'a SessionId,
    ) -> BoxFuture<'a, Result<AbortReceipt, AgentError>> {
        Box::pin(self.controller.abort(session_id))
    }
    fn active_run(&self, session_id: &SessionId) -> Result<Option<RunId>, AgentError> {
        self.controller
            .get(session_id)
            .ok_or(AgentError::NotFound)?
            .active_run()
    }
    fn abort_run<'a>(
        &'a self,
        session_id: &'a SessionId,
        expected: RunId,
    ) -> BoxFuture<'a, Result<AbortReceipt, AgentError>> {
        Box::pin(async move {
            self.controller
                .get(session_id)
                .ok_or(AgentError::NotFound)?
                .abort_run(expected)
                .await
        })
    }
    fn dispose<'a>(&'a self, session_id: &'a SessionId) -> BoxFuture<'a, Result<(), AgentError>> {
        Box::pin(self.controller.dispose(session_id))
    }
    fn shutdown<'a>(&'a self, mode: ShutdownMode) -> BoxFuture<'a, Result<(), AgentError>> {
        Box::pin(self.controller.shutdown(mode))
    }
    fn lifecycle(&self) -> RuntimeLifecycle {
        self.controller.lifecycle()
    }
}

/// 本次进程的第一个运行时序号：非零，且不同进程几乎不会取到同一个值。
fn initial_runtime_id() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| u64::try_from(elapsed.as_nanos()).unwrap_or(u64::MAX))
        .unwrap_or(1)
        .checked_rem(1_000_000_000_000)
        .filter(|value| *value != 0)
        .unwrap_or(1)
}
