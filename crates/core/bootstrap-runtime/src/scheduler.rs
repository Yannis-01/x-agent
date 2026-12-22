//! 宿主审批续期队列与维护排空。

use crate::mock_runtime::agent_loop::{
    CheckpointSealKey, KernelLimits, KernelModelProvider, KernelTextGateway,
};
use crate::{
    ServerState, approval::renewal::QueuedRenewal, model_inference::BoundTurnRuntime,
    observability::component::ObservedProvider, turn_runner::TurnRunnerError,
};
use authorization_and_approval_contracts::RuntimeApprovalStoreError;
use codeagent_plugin_configuration_and_feature_flags::Runtime;
use futures_util::{StreamExt, stream::FuturesUnordered};
use std::{io, sync::Arc, time::Duration};
use tokio::sync::watch;

mod dispatch;
use codeagent_plugin_agent_runtime::maintenance;
use dispatch::{CatalogDispatch, DispatchRuntime, StaticDispatch};
pub(crate) use dispatch::{NativeDispatch, OnlineDispatch};
pub(crate) use maintenance::MaintenanceDispatch;

/// 宿主持有的执行装配状态。仅保留配置和代次句柄，业务状态仍由各插件管理。
///
/// 与 ServerState 一同克隆。维护调度由调度入口直接传参（随主干），这里只保留
/// 内核装配句柄；内核激活记录仍由 runtime_plugins 按原有顺序挂载、重冻和退役。
#[derive(Clone, Default)]
pub(crate) struct ExecutionHostState {
    pub agent_kernel_startup: core_bootstrap_agent_kernel::AgentKernelStartup,
    pub agent_kernel: Option<core_bootstrap_agent_kernel::AgentKernelActivation>,
    /// 协同工具注册后重冻目录时，复用同一工具调用背景登记簿。
    pub agent_kernel_call_contexts:
        Option<Arc<core_bootstrap_agent_kernel::host_adapter::RunCallContexts>>,
}

/// 本机执行的运行时配置快照。时间限制由 Profile 提供。
#[derive(Clone, Copy, Debug)]
pub struct SchedulerSettings {
    limits: KernelLimits,
    drain_timeout: Duration,
}

impl From<&Runtime> for SchedulerSettings {
    fn from(runtime: &Runtime) -> Self {
        // 本机文本 Provider 没有外部费用，消息和模型用量仍设有有限上界。
        let mut limits = KernelLimits::new(64 * 1024, 64_000, 0);
        limits.turn_timeout = Duration::from_secs(runtime.turn_deadline_seconds.min(1800));
        limits.provider_timeout =
            Duration::from_secs(runtime.provider_call_deadline_seconds.min(120));
        limits.tool_timeout = Duration::from_secs(runtime.tool_call_deadline_seconds.min(60));
        Self {
            limits,
            drain_timeout: Duration::from_secs(runtime.maintenance_drain_timeout_seconds.min(60)),
        }
    }
}

mod model_observation;

/// 使用固定 Provider 处理审批续期，保留宿主已有的启动接口。
pub struct TurnScheduler<P, G> {
    provider: P,
    provider_ready: Option<fn(&P) -> bool>,
    gateway: G,
    checkpoint_key: Option<CheckpointSealKey>,
    model_route: Option<model_access_contracts::services::ModelProviderService>,
}

impl<P: KernelModelProvider, G: KernelTextGateway> TurnScheduler<P, G> {
    pub fn new(provider: P, gateway: G) -> Self {
        Self {
            provider,
            provider_ready: None,
            gateway,
            checkpoint_key: None,
            model_route: None,
        }
    }

    /// 用受信任启动器提供的稳定密钥封存待审批的执行状态。
    pub fn with_checkpoint_key(mut self, key: &CheckpointSealKey) -> Self {
        self.checkpoint_key = Some(key.clone());
        self
    }

    pub(crate) fn with_provider_readiness(mut self, is_active: fn(&P) -> bool) -> Self {
        self.provider_ready = Some(is_active);
        self
    }

    pub(crate) fn with_model_route(
        mut self,
        model_route: Option<model_access_contracts::services::ModelProviderService>,
    ) -> Self {
        self.model_route = model_route;
        self
    }

    /// 停止接收新续期请求后等待在途请求完成。
    pub async fn run(
        &self,
        state: ServerState,
        settings: SchedulerSettings,
        shutdown: watch::Receiver<bool>,
    ) -> io::Result<()> {
        self.run_with_maintenance(state, None, settings, shutdown)
            .await
    }

    pub(crate) async fn run_with_maintenance(
        &self,
        state: ServerState,
        maintenance_dispatch: Option<MaintenanceDispatch>,
        settings: SchedulerSettings,
        shutdown: watch::Receiver<bool>,
    ) -> io::Result<()> {
        let store = state.storage.as_ref().ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "turn scheduler requires SQLite",
            )
        })?;
        let model_observer = self
            .provider
            .text_provider_identity()
            .map(|identity| model_observation::TextObservation::new(store.clone(), identity));
        let provider = ObservedProvider(&self.provider);
        let model_runtime = self
            .model_route
            .as_ref()
            .map(|provider| BoundTurnRuntime::new(provider, &state));
        let ready = || {
            self.provider_ready
                .is_none_or(|is_active| is_active(&self.provider))
        };
        let dispatch = StaticDispatch {
            provider: &provider,
            provider_ready: Some(&ready),
            gateway: &self.gateway,
            observer: model_observer.as_ref(),
            checkpoint_key: self.checkpoint_key.as_ref(),
            model_runtime: model_runtime.as_ref(),
        };
        supervise(
            state,
            maintenance_dispatch.as_ref(),
            settings,
            self.checkpoint_key.as_ref(),
            shutdown,
            &dispatch,
        )
        .await
    }
}

pub(crate) async fn run_model_catalog<G: KernelTextGateway>(
    state: ServerState,
    maintenance_dispatch: Option<MaintenanceDispatch>,
    catalog: Arc<model_access_contracts::services::LlmRuntime>,
    gateway: G,
    settings: SchedulerSettings,
    checkpoint_key: Option<CheckpointSealKey>,
    shutdown: watch::Receiver<bool>,
) -> io::Result<()> {
    let dispatch = CatalogDispatch {
        catalog: &catalog,
        gateway: &gateway,
        checkpoint_key: checkpoint_key.as_ref(),
    };
    supervise(
        state,
        maintenance_dispatch.as_ref(),
        settings,
        checkpoint_key.as_ref(),
        shutdown,
        &dispatch,
    )
    .await
}

/// 串行处理审批续期，维护期间拒绝新请求，停机时等待在途请求返回。
async fn supervise(
    state: ServerState,
    maintenance_dispatch: Option<&MaintenanceDispatch>,
    settings: SchedulerSettings,
    checkpoint_key: Option<&CheckpointSealKey>,
    mut shutdown: watch::Receiver<bool>,
    dispatch: &impl DispatchRuntime,
) -> io::Result<()> {
    let store = state.storage.as_ref().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "turn scheduler requires SQLite",
        )
    })?;
    let mut maintenance = maintenance::Maintenance::attach(maintenance_dispatch)?;
    let mut queue = checkpoint_key.and_then(|key| state.reapprovals.attach(key));
    let mut renewals = FuturesUnordered::new();
    while !*shutdown.borrow() && store.runtime_fault().is_none() {
        maintenance.finish_if_idle(renewals.is_empty());
        let deadline = maintenance.deadline();
        tokio::select! {
            biased;
            signal = shutdown.changed() => {
                if signal.is_err() || *shutdown.borrow() {
                    break;
                }
            }
            command = maintenance.command() => maintenance.apply(command, settings.drain_timeout),
            () = maintenance::wait_deadline(deadline) => maintenance.timed_out(),
            Some(()) = renewals.next() => {}
            Some(request) = receive_renewal(&mut queue), if renewals.is_empty() => {
                if maintenance.serving() {
                    renewals.push(renewal_job(
                        dispatch, &state, request, settings.limits, maintenance.signal(&shutdown),
                    ));
                } else {
                    let _ = request.reply.send(Err(RuntimeApprovalStoreError::StateConflict));
                }
            }
        }
    }
    maintenance.close_fence();
    drop(queue);
    while renewals.next().await.is_some() {}
    Ok(())
}

/// 检查存储健康状态，执行续期并回复请求方。
async fn renewal_job(
    dispatch: &impl DispatchRuntime,
    state: &ServerState,
    queued: QueuedRenewal,
    limits: KernelLimits,
    shutdown: watch::Receiver<bool>,
) {
    let result = if *shutdown.borrow()
        || state
            .storage
            .as_ref()
            .is_some_and(|store| store.runtime_fault().is_some())
    {
        Err(TurnRunnerError::Shutdown)
    } else {
        dispatch
            .renew(state, queued.command, limits, shutdown)
            .await
    };
    let _ = queued
        .reply
        .send(result.map_err(RuntimeApprovalStoreError::from));
}

/// 未配置检查点密钥时只等待维护和停机事件。
async fn receive_renewal(
    queue: &mut Option<tokio::sync::mpsc::Receiver<QueuedRenewal>>,
) -> Option<QueuedRenewal> {
    match queue {
        Some(queue) => queue.recv().await,
        None => std::future::pending().await,
    }
}

#[cfg(test)]
#[path = "../tests/unit/scheduler.rs"]
mod tests;
