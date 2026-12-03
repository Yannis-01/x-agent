//! Worker Host 的工厂、会话与调用端口，不引用宿主实现类型。
use crate::worker_host::*;
use configuration_and_feature_flags_contracts::ConfigSnapshot;
use configuration_and_feature_flags_contracts::services::ProfileView;
use cordis_rs::Service;
use core_contracts::runtime_health::RuntimeHealthReport;
use external_wire::worker as wire;
use futures_util::future::BoxFuture;
use std::{future::Future, sync::Arc, time::Duration};
use tokio::{sync::watch, time::Instant};

#[tonic::async_trait]
impl<T: ReadOnlyWorker + ?Sized> ReadOnlyWorker for Arc<T> {
    async fn invoke(&self, capability: &str, input: Vec<u8>) -> Result<Vec<u8>, WorkerReadError> {
        self.as_ref().invoke(capability, input).await
    }
}

pub trait WorkerCandidateSource: Send {
    fn readiness(&self) -> watch::Receiver<WorkerReadiness>;
    fn candidate_profile(&self) -> Option<WorkerCandidateProfile<'_>>;
    fn take_candidate_observer(&mut self) -> Option<watch::Receiver<WorkerReadiness>>;
}
pub trait WorkerHostObserver: Send + Sync {
    fn active_calls(&self) -> Option<u32>;
    fn fault_observation(&self) -> WorkerFaultObservation;
}
#[derive(Clone)]
pub struct WorkerHostObservation(Arc<dyn WorkerHostObserver>);
impl WorkerHostObservation {
    pub fn new(observer: impl WorkerHostObserver + 'static) -> Self {
        Self(Arc::new(observer))
    }
    pub fn active_calls(&self) -> Option<u32> {
        self.0.active_calls()
    }
    pub fn fault_observation(&self) -> WorkerFaultObservation {
        self.0.fault_observation()
    }
}
pub trait WorkerSessionBackend: WorkerCandidateSource + 'static {
    fn require_process_health(self: Box<Self>) -> Box<dyn WorkerSessionBackend>;
    fn health_observation(&self) -> WorkerHostObservation;
    fn follow_health_profile(
        &self,
        profile: Option<ProfileView>,
        baseline: Option<Duration>,
    ) -> BoxFuture<'static, ()>;
    fn serve<'a>(
        self: Box<Self>,
        io: LocalWorkerIo,
        stop: BoxFuture<'a, ()>,
    ) -> BoxFuture<'a, Result<(), tonic::transport::Error>>;
}
pub struct WorkerSession(Box<dyn WorkerSessionBackend>);
impl WorkerSession {
    pub fn new(backend: impl WorkerSessionBackend) -> Self {
        Self(Box::new(backend))
    }
    pub fn require_process_health(self) -> Self {
        Self(self.0.require_process_health())
    }
    pub fn readiness(&self) -> watch::Receiver<WorkerReadiness> {
        self.0.readiness()
    }
    pub fn health_observation(&self) -> WorkerHostObservation {
        self.0.health_observation()
    }
    pub fn follow_health_profile(
        &self,
        profile: Option<ProfileView>,
        baseline: Option<Duration>,
    ) -> BoxFuture<'static, ()> {
        self.0.follow_health_profile(profile, baseline)
    }
    pub async fn serve(
        self,
        io: LocalWorkerIo,
        stop: impl Future<Output = ()> + Send,
    ) -> Result<(), tonic::transport::Error> {
        self.0.serve(io, Box::pin(stop)).await
    }
}
impl WorkerCandidateSource for WorkerSession {
    fn readiness(&self) -> watch::Receiver<WorkerReadiness> {
        self.0.readiness()
    }
    fn candidate_profile(&self) -> Option<WorkerCandidateProfile<'_>> {
        self.0.candidate_profile()
    }
    fn take_candidate_observer(&mut self) -> Option<watch::Receiver<WorkerReadiness>> {
        self.0.take_candidate_observer()
    }
}

pub struct CandidateRequest<'a> {
    pub config: WorkerRpcConfig,
    pub worker: Arc<dyn ReadOnlyWorker>,
    pub report: Arc<dyn Fn(InterruptedInvocation) + Send + Sync>,
    pub snapshot: &'a ConfigSnapshot,
    pub baseline: Option<Duration>,
    pub probe: BoxFuture<'static, Result<(), WorkerReadError>>,
}
#[derive(Clone, Copy)]
pub enum RemoteConnectMode {
    ReadOnly,
    Monitored {
        health: RemoteHealthConfig,
        model_input: bool,
    },
    Stateful {
        health: RemoteHealthConfig,
    },
    PendingState,
    Migration,
}
#[tonic::async_trait]
pub trait WorkerHostFactory: Send + Sync + 'static {
    fn is_available(&self) -> bool;
    fn active_connections(&self) -> usize;
    fn open_candidate(&self, request: CandidateRequest<'_>)
    -> Result<WorkerSession, tonic::Status>;
    async fn connect(
        &self,
        io: LocalWorkerIo,
        config: WorkerRpcConfig,
        timeout: Duration,
        mode: RemoteConnectMode,
    ) -> Result<ReadOnlyRemote, RemoteError>;
}
#[derive(Clone)]
pub struct WorkerHostService(Arc<dyn WorkerHostFactory>);
impl WorkerHostService {
    pub fn new(factory: impl WorkerHostFactory) -> Self {
        Self(Arc::new(factory))
    }
    pub fn is_available(&self) -> bool {
        self.0.is_available()
    }
    pub fn active_connections(&self) -> usize {
        self.0.active_connections()
    }
    #[allow(clippy::too_many_arguments)]
    pub fn open_candidate(
        &self,
        config: WorkerRpcConfig,
        worker: impl ReadOnlyWorker,
        report: impl Fn(InterruptedInvocation) + Send + Sync + 'static,
        snapshot: &ConfigSnapshot,
        baseline: Option<Duration>,
        probe: impl Future<Output = Result<(), WorkerReadError>> + Send + 'static,
    ) -> Result<WorkerSession, tonic::Status> {
        self.0.open_candidate(CandidateRequest {
            config,
            worker: Arc::new(worker),
            report: Arc::new(report),
            snapshot,
            baseline,
            probe: Box::pin(probe),
        })
    }
    pub async fn connect(
        &self,
        io: LocalWorkerIo,
        config: WorkerRpcConfig,
        timeout: Duration,
        mode: RemoteConnectMode,
    ) -> Result<ReadOnlyRemote, RemoteError> {
        self.0.connect(io, config, timeout, mode).await
    }
}
impl Service for WorkerHostService {
    const NAME: &'static str = "codeagent.worker-host";
}

#[tonic::async_trait]
pub trait RemoteBackend: Send + Sync + 'static {
    fn with_faults(&self, faults: WorkerFaultObservation) -> ReadOnlyRemote;
    fn with_migration(
        &self,
        package: String,
        schema: String,
    ) -> Result<ReadOnlyRemote, RemoteError>;
    fn last_fault(&self) -> Option<WorkerFault>;
    fn active_calls(&self) -> Option<u32>;
    fn health_report(&self) -> Option<RuntimeHealthReport>;
    async fn wait_until_unavailable(&self);
    async fn supervise_health(&self);
    async fn follow_health_profile(&self, profile: Option<ProfileView>, baseline: Option<Duration>);
    async fn manual_health_probe(&self, budget: Duration) -> Result<WorkerProbeState, RemoteError>;
    async fn invoke(
        &self,
        request: wire::InvokeRequest,
        deadline: Instant,
        cancelled: BoxFuture<'_, ()>,
    ) -> Result<String, RemoteError>;
    async fn invoke_stream(
        &self,
        request: wire::InvokeRequest,
        deadline: Instant,
        cancelled: BoxFuture<'_, ()>,
    ) -> Result<String, RemoteError>;
    async fn invoke_measured(
        &self,
        request: wire::InvokeRequest,
        deadline: Instant,
        cancelled: BoxFuture<'_, ()>,
    ) -> Result<MeasuredText, RemoteError>;
    async fn invoke_stateful_text(
        &self,
        request: wire::InvokeRequest,
        snapshot: StatefulTextSnapshot<'_>,
        deadline: Instant,
        cancelled: BoxFuture<'_, ()>,
    ) -> Result<StatefulTextReply, RemoteError>;
    async fn invoke_validated<'a>(
        &'a self,
        request: wire::InvokeRequest,
        deadline: Instant,
        cancelled: BoxFuture<'a, ()>,
        validate: Box<dyn FnOnce(String) -> Result<(), RemoteError> + Send + 'a>,
    ) -> Result<(), RemoteError>;
    async fn restore_state(
        &self,
        snapshot: &WorkerStateSnapshot,
        deadline: Instant,
    ) -> Result<(), RemoteError>;
    async fn migrate_state(
        &self,
        source: WorkerStateMigration<'_>,
        deadline: Instant,
    ) -> Result<MigratedWorkerState, RemoteError>;
}

#[derive(Clone)]
pub struct ReadOnlyRemote(Arc<dyn RemoteBackend>);
impl ReadOnlyRemote {
    pub fn new(backend: impl RemoteBackend) -> Self {
        Self(Arc::new(backend))
    }
    pub fn with_fault_observation(self, faults: WorkerFaultObservation) -> Self {
        self.0.with_faults(faults)
    }
    pub fn with_state_migration(
        self,
        package: String,
        schema: String,
    ) -> Result<Self, RemoteError> {
        self.0.with_migration(package, schema)
    }
    pub fn last_fault(&self) -> Option<WorkerFault> {
        self.0.last_fault()
    }
    pub fn active_calls(&self) -> Option<u32> {
        self.0.active_calls()
    }
    pub fn health_report(&self) -> Option<RuntimeHealthReport> {
        self.0.health_report()
    }
    pub async fn wait_until_unavailable(&self) {
        self.0.wait_until_unavailable().await
    }
    pub async fn supervise_health(&self) {
        self.0.supervise_health().await
    }
    pub async fn follow_health_profile(
        &self,
        profile: Option<ProfileView>,
        baseline: Option<Duration>,
    ) {
        self.0.follow_health_profile(profile, baseline).await
    }
    pub async fn manual_health_probe(
        &self,
        budget: Duration,
    ) -> Result<WorkerProbeState, RemoteError> {
        self.0.manual_health_probe(budget).await
    }
    pub async fn invoke(
        &self,
        request: wire::InvokeRequest,
        deadline: Instant,
        cancelled: impl Future<Output = ()> + Send,
    ) -> Result<String, RemoteError> {
        self.0.invoke(request, deadline, Box::pin(cancelled)).await
    }
    pub async fn invoke_stream(
        &self,
        request: wire::InvokeRequest,
        deadline: Instant,
        cancelled: impl Future<Output = ()> + Send,
    ) -> Result<String, RemoteError> {
        self.0
            .invoke_stream(request, deadline, Box::pin(cancelled))
            .await
    }
    pub async fn invoke_measured(
        &self,
        request: wire::InvokeRequest,
        deadline: Instant,
        cancelled: impl Future<Output = ()> + Send,
    ) -> Result<MeasuredText, RemoteError> {
        self.0
            .invoke_measured(request, deadline, Box::pin(cancelled))
            .await
    }
    pub async fn invoke_stateful_text(
        &self,
        request: wire::InvokeRequest,
        snapshot: StatefulTextSnapshot<'_>,
        deadline: Instant,
        cancelled: impl Future<Output = ()> + Send,
    ) -> Result<StatefulTextReply, RemoteError> {
        self.0
            .invoke_stateful_text(request, snapshot, deadline, Box::pin(cancelled))
            .await
    }
    pub async fn invoke_validated<T: Send>(
        &self,
        request: wire::InvokeRequest,
        deadline: Instant,
        cancelled: impl Future<Output = ()> + Send,
        validate: impl FnOnce(String) -> Result<T, RemoteError> + Send,
    ) -> Result<T, RemoteError> {
        let mut output = None;
        {
            let target = &mut output;
            self.0
                .invoke_validated(
                    request,
                    deadline,
                    Box::pin(cancelled),
                    Box::new(move |text| {
                        *target = Some(validate(text)?);
                        Ok(())
                    }),
                )
                .await?;
        }
        output.ok_or(RemoteError::InvalidReply)
    }
    pub async fn restore_state(
        &self,
        snapshot: &WorkerStateSnapshot,
        deadline: Instant,
    ) -> Result<(), RemoteError> {
        self.0.restore_state(snapshot, deadline).await
    }
    pub async fn migrate_state(
        &self,
        source: WorkerStateMigration<'_>,
        deadline: Instant,
    ) -> Result<MigratedWorkerState, RemoteError> {
        self.0.migrate_state(source, deadline).await
    }
}
