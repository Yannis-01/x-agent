//! 活动 Turn 的本地后台监督器。

use crate::mock_runtime::agent_loop::{
    CheckpointSealKey, KernelContext, KernelLimits, KernelModelProvider, KernelTextGateway,
};
use crate::mock_runtime::application::TurnSnapshot;
use crate::{
    ServerState, TurnPersistenceError,
    approval::renewal::QueuedRenewal,
    memory_ranker::MemoryRanker,
    model_inference::BoundTurnRuntime,
    observability::{self, component::ObservedProvider},
    turn_runner::{PendingApproval, TurnRunOutcome, TurnRunnerError},
};
use codeagent_plugin_configuration_and_feature_flags::Runtime;
use codeagent_plugin_session_management::storage::{LinkedApprovalState, StorageError};
use core_contracts::{CallContext, CancellationToken, SessionId, TurnId, TurnState};
use futures_util::{StreamExt, stream::FuturesUnordered};
use std::{
    collections::HashMap,
    io,
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::{
    sync::{mpsc, watch},
    time::{MissedTickBehavior, interval, sleep},
};
use tracing::Instrument;

mod approval_expiry;
mod approval_ready;
mod dispatch;
mod maintenance;
use dispatch::{CatalogDispatch, DispatchRuntime, StaticDispatch};
pub(crate) use dispatch::{NativeDispatch, OnlineDispatch};
pub(crate) use maintenance::MaintenanceDispatch;

/// 宿主持有的执行装配状态。仅保留配置和代次句柄，业务状态仍由各插件管理。
///
/// 与 ServerState 一同克隆；维护调度和工具上下文继续共享原有句柄，
/// 内核激活记录仍由 runtime_plugins 按原有顺序挂载、重冻和退役。
#[derive(Clone, Default)]
pub(crate) struct ExecutionHostState {
    pub maintenance_dispatch: Option<MaintenanceDispatch>,
    pub agent_kernel_startup: crate::service::AgentKernelStartup,
    pub agent_kernel: Option<crate::service::AgentKernelActivation>,
    /// 协同工具注册后重冻目录时，复用同一工具调用背景登记簿。
    pub agent_kernel_call_contexts:
        Option<Arc<crate::service::agent_kernel::host_adapter::RunCallContexts>>,
}

/// 本机执行的运行时配置快照。时间限制由 Profile 提供。
#[derive(Clone, Copy, Debug)]
pub struct SchedulerSettings {
    limits: KernelLimits,
    drain_timeout: Duration,
    memory_retrieval_enabled: bool,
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
            memory_retrieval_enabled: runtime.memory_retrieval_enabled,
        }
    }
}

const MAX_CONCURRENT_TURNS: usize = 4;
const DISCOVERY_INTERVAL: Duration = Duration::from_millis(50);
const DISPATCH_RETRY_DELAY: Duration = Duration::from_secs(1);

mod model_observation;

/// 监督本机 Provider 与纯文本能力，按各 Session 的执行槽选择已持久接纳的工作。
pub struct TurnScheduler<P, G> {
    provider: P,
    provider_ready: Option<fn(&P) -> bool>,
    gateway: G,
    checkpoint_key: Option<CheckpointSealKey>,
    memory_ranker: Option<Arc<crate::wasi_memory::WasiMemory>>,
    model_route: Option<model_access_contracts::services::ModelProviderService>,
}

impl<P: KernelModelProvider, G: KernelTextGateway> TurnScheduler<P, G> {
    pub fn new(provider: P, gateway: G) -> Self {
        Self {
            provider,
            provider_ready: None,
            gateway,
            checkpoint_key: None,
            memory_ranker: None,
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

    pub(crate) fn with_memory_ranker(
        mut self,
        ranker: Arc<crate::wasi_memory::WasiMemory>,
    ) -> Self {
        self.memory_ranker = Some(ranker);
        self
    }

    /// 停止信号先封闭派发，再按 Profile 排空未完成的模型调用。
    pub async fn run(
        &self,
        state: ServerState,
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
            memory_retrieval_enabled: settings.memory_retrieval_enabled,
            memory_ranker: self.memory_ranker.clone().map(MemoryRanker::Wasi),
            model_runtime: model_runtime.as_ref(),
        };
        supervise(
            state,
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
        memory_retrieval_enabled: settings.memory_retrieval_enabled,
    };
    supervise(
        state,
        settings,
        checkpoint_key.as_ref(),
        shutdown,
        &dispatch,
    )
    .await
}

async fn supervise(
    state: ServerState,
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
    let mut jobs = FuturesUnordered::new();
    let mut work = WorkSet::default();
    let mut expiry = approval_expiry::ApprovalExpiry::new(checkpoint_key);
    let mut approval_ready = approval_ready::ApprovalReady::default();
    let mut renewal_queue = checkpoint_key.and_then(|key| state.reapprovals.attach(key));
    let mut renewals = FuturesUnordered::new();
    let mut maintenance =
        maintenance::Maintenance::attach(state.execution_host.maintenance_dispatch.as_ref())?;
    let mut ticks = interval(DISCOVERY_INTERVAL);
    ticks.set_missed_tick_behavior(MissedTickBehavior::Skip);
    let mut drain_failure = None;

    while !*shutdown.borrow() && store.runtime_fault().is_none() {
        maintenance.finish_if_idle(
            jobs.is_empty()
                && renewals.is_empty()
                && !expiry.is_pending()
                && !approval_ready.is_pending(),
        );
        let serving = maintenance.serving();
        let maintenance_deadline = maintenance.deadline();
        tokio::select! {
            biased;
            signal = shutdown.changed() => {
                if signal.is_err() || *shutdown.borrow() {
                    break;
                }
            }
            command = maintenance.command() => {
                maintenance.apply(command, settings.drain_timeout);
            }
            () = maintenance::wait_deadline(maintenance_deadline) => {
                work.cancel_running();
                maintenance.timed_out();
            }
            Some(completion) = jobs.next() => {
                if let Some(error) = work.complete(completion) {
                    maintenance.record_failure(error);
                }
            }
            Some(queued) = receive_renewal(&mut renewal_queue), if renewals.is_empty() => {
                if serving {
                    renewals.push(renewal_job(dispatch, &state, queued, settings.limits, maintenance.signal(&shutdown)));
                } else {
                    // 维护前已接收但尚未派发的续期没有写入，立即结束原请求。
                    let _ = queued.reply.send(Err(TurnRunnerError::NotActive));
                }
            }
            Some(()) = renewals.next() => {}
            () = expiry.complete() => {}
            () = approval_ready.complete() => {}
            _ = ticks.tick(), if serving => {
                // 接纳事务占用应用锁时等待下一次扫描，避免延误已有模型的取消与时限。
                let mut active = match state.try_lock_app() {
                    Ok(app) => app.active_turns(),
                    Err(crate::mock_runtime::application::AppAccessError::Busy) => continue,
                    Err(_) => {
                        drain_failure = Some(io::Error::other("application state cannot be read"));
                        break;
                    }
                };
                active.sort_unstable_by(|left, right| left.session_id.cmp(&right.session_id));
                work.retain_current(&active);
                expiry.schedule(&state, &active);
                if checkpoint_key.is_some() {
                    approval_ready.scan(&state, &active);
                }
                for turn in active {
                    if jobs.len() == MAX_CONCURRENT_TURNS || store.runtime_fault().is_some() {
                        break;
                    }
                    let approval = approval_ready.disposition(&turn);
                    if let Some(cancel) = work.reserve(&turn, approval) {
                        jobs.push(execute_turn(dispatch, &state, turn, settings, maintenance.signal(&shutdown), cancel, approval));
                    }
                }
            }
        }
    }
    maintenance.close_fence();
    drop(renewal_queue);
    let deadline = sleep(settings.drain_timeout);
    tokio::pin!(deadline);
    let mut cancellation_sent = false;
    while !jobs.is_empty() || !renewals.is_empty() {
        tokio::select! {
            _ = &mut deadline, if !cancellation_sent => {
                // 排空到期后取消当前 Provider 调用，再等待 Suspended 原子提交。
                work.cancel_running();
                cancellation_sent = true;
            }
            Some(completion) = jobs.next() => {
                if let Some(error) = work.complete(completion)
                    && store.runtime_fault().is_none()
                {
                    drain_failure.get_or_insert(error);
                }
            }
            Some(()) = renewals.next() => {}
        }
    }
    expiry.drain().await;
    approval_ready.drain().await;
    drain_failure.map_or(Ok(()), Err)
}

async fn receive_renewal(
    queue: &mut Option<mpsc::Receiver<QueuedRenewal>>,
) -> Option<QueuedRenewal> {
    match queue {
        Some(queue) => queue.recv().await,
        None => std::future::pending().await,
    }
}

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
    let _ = queued.reply.send(result);
}

#[derive(Default)]
struct WorkSet {
    running: HashMap<SessionId, CancellationToken>,
    blocked: HashMap<(TurnId, i64, Option<LinkedApprovalState>), Option<Instant>>,
    // 等待人工审批的句柄只在此进程内保留。扫描器不代替人做审批决策。
    approvals: HashMap<TurnId, PendingApproval>,
}

impl WorkSet {
    fn retain_current(&mut self, active: &[TurnSnapshot]) {
        let current: HashMap<_, _> = active.iter().map(|turn| (&turn.turn_id, turn)).collect();
        self.blocked.retain(|(id, version, _), _| {
            current
                .get(id)
                .is_some_and(|turn| turn.state_version == *version)
        });
        self.approvals.retain(|id, _| {
            current
                .get(id)
                .is_some_and(|turn| turn.state == TurnState::WaitingApproval)
        });
    }

    fn reserve(
        &mut self,
        turn: &TurnSnapshot,
        approval: Option<LinkedApprovalState>,
    ) -> Option<CancellationToken> {
        if !(turn.state == TurnState::Running || approval.is_some())
            || self.running.contains_key(&turn.session_id)
            || self
                .blocked
                .get(&(turn.turn_id.clone(), turn.state_version, approval))
                .is_some_and(|retry| retry.is_none_or(|deadline| Instant::now() < deadline))
        {
            return None;
        }
        let cancel = CancellationToken::new();
        self.running.insert(turn.session_id.clone(), cancel.clone());
        Some(cancel)
    }

    fn complete(&mut self, completion: Completion) -> Option<io::Error> {
        let Completion {
            turn,
            result,
            approval,
        } = completion;
        self.running.remove(&turn.session_id);
        match result {
            Ok(None | Some(TurnRunOutcome::Completed { .. })) => None,
            Ok(Some(TurnRunOutcome::WaitingApproval(pending))) => {
                if !pending.is_durable() {
                    self.approvals.insert(turn.turn_id, pending);
                }
                None
            }
            // 人工维护结束后，尚未取得执行权的 Turn 仍可按原版本开始。
            Err(TurnRunnerError::Shutdown) => None,
            Err(error) => {
                // 内核不可用时尚未领取作业，可按原版本退避重试。已决审批的临时存储
                // 故障也按等待版本重试，续跑事务若已提交则原版本无法再次派发。
                let retry = (matches!(&error, TurnRunnerError::KernelUnavailable)
                    || (approval.is_some()
                        && matches!(
                            &error,
                            TurnRunnerError::PinnedRouteUnavailable
                                | TurnRunnerError::CheckpointStorage(
                                    authorization_and_approval_contracts::RuntimeApprovalStoreError::Unavailable
                                        | authorization_and_approval_contracts::RuntimeApprovalStoreError::WriteContention
                                        | authorization_and_approval_contracts::RuntimeApprovalStoreError::OutcomeUnknown
                                )
                                | TurnRunnerError::Storage(
                                    StorageError::Sqlite(_) | StorageError::Conflict(_)
                                )
                                | TurnRunnerError::Persistence(TurnPersistenceError::Storage(
                                    StorageError::Sqlite(_) | StorageError::Conflict(_)
                                ))
                        )))
                .then(|| Instant::now() + DISPATCH_RETRY_DELAY);
                self.blocked
                    .insert((turn.turn_id.clone(), turn.state_version, approval), retry);
                match error {
                    TurnRunnerError::NotActive
                    | TurnRunnerError::AlreadyClaimed
                    | TurnRunnerError::KernelUnavailable
                    | TurnRunnerError::PinnedRouteUnavailable
                    | TurnRunnerError::Kernel(_) => None,
                    other => {
                        tracing::warn!(turn_id = %turn.turn_id, error = %other, "scheduled turn could not complete");
                        Some(io::Error::other(other))
                    }
                }
            }
        }
    }

    fn cancel_running(&self) {
        for cancel in self.running.values() {
            cancel.cancel();
        }
    }
}

struct Completion {
    turn: TurnSnapshot,
    result: Result<Option<TurnRunOutcome>, TurnRunnerError>,
    approval: Option<LinkedApprovalState>,
}

async fn execute_turn(
    dispatch: &impl DispatchRuntime,
    state: &ServerState,
    turn: TurnSnapshot,
    settings: SchedulerSettings,
    shutdown: watch::Receiver<bool>,
    cancel: CancellationToken,
    approval: Option<LinkedApprovalState>,
) -> Completion {
    if *shutdown.borrow()
        || state
            .storage
            .as_ref()
            .is_some_and(|store| store.runtime_fault().is_some())
    {
        return Completion {
            turn,
            result: Err(TurnRunnerError::Shutdown),
            approval,
        };
    }
    let request = format!("turn-execution:{}:{}", turn.turn_id, turn.state_version);
    let span = observability::turn_span(approval.is_some());
    // 仅在导出启用时使用追踪生成的关联标识。稳定请求标识和未配置导出时的接口行为保持原样。
    let trace_id = observability::trace_id(&span).unwrap_or_else(|| request.clone());
    // 本机单用户服务提供统一主体，消费者的承载协议不参与 Provider 身份选择。
    let mut call = CallContext::new(
        request.as_str().into(),
        trace_id.into(),
        Instant::now() + settings.limits.turn_timeout,
        "local-user".into(),
    );
    call.session_id = Some(turn.session_id.clone());
    call.turn_id = Some(turn.turn_id.clone());
    call.cancellation_token = cancel;
    let context = KernelContext {
        call,
        limits: settings.limits,
    };
    let result = async {
        let result = dispatch
            .execute(state, &turn, context, approval, shutdown)
            .await;
        let outcome = match &result {
            Ok(Some(TurnRunOutcome::Completed { .. })) => "completed",
            Ok(Some(TurnRunOutcome::WaitingApproval(_))) => "waiting_approval",
            Ok(None) => "closed",
            Err(TurnRunnerError::Shutdown) => "shutdown",
            Err(_) => "failed",
        };
        tracing::Span::current().record("outcome", outcome);
        result
    }
    .instrument(span)
    .await;
    Completion {
        turn,
        result,
        approval,
    }
}
