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
use codeagent_plugin_session_management::storage::{
    LinkedApprovalState, SqliteStore, StorageError,
};
use core_contracts::{CallContext, CancellationToken, SessionId, TurnId, TurnState};
use std::{
    io,
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::sync::watch;
use tracing::Instrument;

mod approval_expiry;
mod approval_ready;
mod dispatch;
use codeagent_plugin_agent_runtime::{
    dispatch_supervisor::{
        self, DispatchApprovals, DispatchBackend, DispatchOutcome, DispatchTurn,
    },
    maintenance,
};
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
    shutdown: watch::Receiver<bool>,
    dispatch: &impl DispatchRuntime,
) -> io::Result<()> {
    let store = state.storage.as_ref().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "turn scheduler requires SQLite",
        )
    })?;
    dispatch_supervisor::supervise(
        &HostDispatch {
            state: &state,
            settings,
            dispatch,
            store,
        },
        Approvals {
            state: &state,
            expiry: approval_expiry::ApprovalExpiry::new(checkpoint_key),
            ready: checkpoint_key.map(|_| approval_ready::ApprovalReady::default()),
        },
        state.execution_host.maintenance_dispatch.as_ref(),
        checkpoint_key.and_then(|key| state.reapprovals.attach(key)),
        shutdown,
        settings.drain_timeout,
    )
    .await
}

struct HostDispatch<'a, D> {
    state: &'a ServerState,
    settings: SchedulerSettings,
    dispatch: &'a D,
    store: &'a SqliteStore,
}

impl<D: DispatchRuntime> DispatchBackend for HostDispatch<'_, D> {
    type Turn = HostTurn;
    type Approval = LinkedApprovalState;
    type Pending = PendingApproval;
    type Renewal = QueuedRenewal;

    fn faulted(&self) -> bool {
        self.store.runtime_fault().is_some()
    }

    fn active(&self) -> io::Result<Option<Vec<HostTurn>>> {
        match self.state.try_lock_app() {
            Ok(app) => Ok(Some(app.active_turns().into_iter().map(HostTurn).collect())),
            Err(crate::mock_runtime::application::AppAccessError::Busy) => Ok(None),
            Err(_) => Err(io::Error::other("application state cannot be read")),
        }
    }

    async fn execute(
        &self,
        turn: HostTurn,
        shutdown: watch::Receiver<bool>,
        cancel: CancellationToken,
        approval: Option<LinkedApprovalState>,
    ) -> (
        HostTurn,
        Option<LinkedApprovalState>,
        DispatchOutcome<PendingApproval>,
    ) {
        let completion = execute_turn(
            self.dispatch,
            self.state,
            turn.0,
            self.settings,
            shutdown,
            cancel,
            approval,
        )
        .await;
        let outcome = classify_completion(&completion.turn, completion.approval, completion.result);
        (HostTurn(completion.turn), completion.approval, outcome)
    }
    async fn renew(&self, queued: QueuedRenewal, shutdown: watch::Receiver<bool>) {
        renewal_job(
            self.dispatch,
            self.state,
            queued,
            self.settings.limits,
            shutdown,
        )
        .await;
    }
    fn reject_renewal(&self, queued: QueuedRenewal) {
        let _ = queued.reply.send(Err(TurnRunnerError::NotActive));
    }
}

struct HostTurn(TurnSnapshot);

impl DispatchTurn for HostTurn {
    fn session(&self) -> &SessionId {
        &self.0.session_id
    }
    fn id(&self) -> &TurnId {
        &self.0.turn_id
    }
    fn version(&self) -> i64 {
        self.0.state_version
    }
    fn running(&self) -> bool {
        self.0.state == TurnState::Running
    }
    fn waiting_approval(&self) -> bool {
        self.0.state == TurnState::WaitingApproval
    }
}

struct Approvals<'a> {
    state: &'a ServerState,
    expiry: approval_expiry::ApprovalExpiry<'a>,
    ready: Option<approval_ready::ApprovalReady>,
}

impl DispatchApprovals<HostTurn, LinkedApprovalState> for Approvals<'_> {
    fn pending(&self) -> bool {
        self.expiry.is_pending() || self.ready.as_ref().is_some_and(|ready| ready.is_pending())
    }
    fn scan(&mut self, turns: &[HostTurn]) {
        let turns: Vec<_> = turns.iter().map(|turn| turn.0.clone()).collect();
        self.expiry.schedule(self.state, &turns);
        if let Some(ready) = &mut self.ready {
            ready.scan(self.state, &turns);
        }
    }
    fn disposition(&self, turn: &HostTurn) -> Option<LinkedApprovalState> {
        self.ready
            .as_ref()
            .and_then(|ready| ready.disposition(&turn.0))
    }
    async fn complete(&mut self) {
        if let Some(ready) = &mut self.ready {
            tokio::select! {
                biased;
                () = self.expiry.complete() => {},
                () = ready.complete() => {},
            }
        } else {
            self.expiry.complete().await;
        }
    }
    async fn drain(&mut self) {
        self.expiry.drain().await;
        if let Some(ready) = &mut self.ready {
            ready.drain().await;
        }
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

fn classify_completion(
    turn: &TurnSnapshot,
    approval: Option<LinkedApprovalState>,
    result: Result<Option<TurnRunOutcome>, TurnRunnerError>,
) -> DispatchOutcome<PendingApproval> {
    match result {
        Ok(None | Some(TurnRunOutcome::Completed { .. })) => DispatchOutcome::Released,
        Ok(Some(TurnRunOutcome::WaitingApproval(pending))) => {
            if pending.is_durable() {
                DispatchOutcome::Released
            } else {
                DispatchOutcome::WaitingApproval(pending)
            }
        }
        // 人工维护结束后，尚未取得执行权的 Turn 仍可按原版本开始。
        Err(TurnRunnerError::Shutdown) => DispatchOutcome::Released,
        Err(error) => {
            // 内核不可用时尚未领取作业，可按原版本退避重试。已决审批的临时存储
            // 故障也按等待版本重试，续跑事务若已提交则原版本无法再次派发。
            let retry = matches!(&error, TurnRunnerError::KernelUnavailable)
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
                        ));
            let failure = match error {
                TurnRunnerError::NotActive
                | TurnRunnerError::AlreadyClaimed
                | TurnRunnerError::KernelUnavailable
                | TurnRunnerError::PinnedRouteUnavailable
                | TurnRunnerError::Kernel(_) => None,
                other => {
                    tracing::warn!(turn_id = %turn.turn_id, error = %other, "scheduled turn could not complete");
                    Some(io::Error::other(other))
                }
            };
            DispatchOutcome::Blocked { retry, failure }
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
