//! 公共端口到 Host 协议实现的适配；工厂与连接继续绑定当前运行代次。
use crate::worker_host::{
    remote::ReadOnlyRemote as TransportRemote,
    rpc::{LocalWorkerHost, WorkerHostObservation as HostObservation},
};
use configuration_and_feature_flags_contracts::services::ProfileView;
use core_contracts::runtime_health::RuntimeHealthReport;
use core_runtime_services::worker_host::*;
use external_wire::worker as wire;
use futures_util::future::BoxFuture;
use std::{sync::Arc, time::Duration};
use tokio::{sync::watch, time::Instant};

pub(super) struct ManagedFactory {
    pub generation: Option<Arc<super::WorkerHostGeneration>>,
}
#[tonic::async_trait]
impl WorkerHostFactory for ManagedFactory {
    fn is_available(&self) -> bool {
        self.generation
            .as_ref()
            .is_none_or(|g| !g.cancellation.is_cancelled())
    }
    fn active_connections(&self) -> usize {
        self.generation.as_ref().map_or(0, |g| g.active_count())
    }
    fn open_candidate(&self, r: CandidateRequest<'_>) -> Result<WorkerSession, tonic::Status> {
        if !self.is_available() {
            return Err(tonic::Status::unavailable(
                "worker host generation is unavailable",
            ));
        }
        let report = r.report;
        let mut host = LocalWorkerHost::with_published_profile(
            r.config,
            r.worker,
            move |interruption| report(interruption),
            r.snapshot,
            r.baseline,
            r.probe,
        )?;
        if let Some(generation) = &self.generation {
            host = host.with_generation(generation.clone());
        }
        Ok(WorkerSession::new(host))
    }
    async fn connect(
        &self,
        io: LocalWorkerIo,
        config: WorkerRpcConfig,
        timeout: Duration,
        mode: RemoteConnectMode,
    ) -> Result<ReadOnlyRemote, RemoteError> {
        if !self.is_available() {
            return Err(RemoteError::Unavailable);
        }
        let _lease = self
            .generation
            .as_ref()
            .map(|g| g.enter().ok_or(RemoteError::Unavailable))
            .transpose()?;
        let io = match &self.generation {
            Some(generation) => LocalWorkerIo::new(GenerationIo::new(io, generation.clone())?),
            None => io,
        };
        let connect = async {
            match mode {
                RemoteConnectMode::ReadOnly => TransportRemote::connect(io, &config, timeout).await,
                RemoteConnectMode::Monitored {
                    health,
                    model_input,
                } => {
                    TransportRemote::connect_monitored(io, &config, timeout, health, model_input)
                        .await
                }
                RemoteConnectMode::Stateful { health } => {
                    TransportRemote::connect_stateful_text(io, &config, timeout, health).await
                }
                RemoteConnectMode::PendingState => {
                    TransportRemote::connect_for_pending_state(io, &config, timeout).await
                }
                RemoteConnectMode::Migration => {
                    TransportRemote::connect_for_migration(io, &config, timeout).await
                }
            }
        };
        let peer = match &self.generation {
            Some(generation) => tokio::select! {
                biased;
                _ = generation.cancelled() => return Err(RemoteError::Unavailable),
                peer = connect => peer?,
            },
            None => connect.await?,
        };
        Ok(peer.with_generation(self.generation.clone()).into())
    }
}

impl WorkerCandidateSource for LocalWorkerHost {
    fn readiness(&self) -> watch::Receiver<WorkerReadiness> {
        LocalWorkerHost::readiness(self)
    }
    fn candidate_profile(&self) -> Option<WorkerCandidateProfile<'_>> {
        LocalWorkerHost::candidate_profile(self)
    }
    fn take_candidate_observer(&mut self) -> Option<watch::Receiver<WorkerReadiness>> {
        LocalWorkerHost::take_candidate_observer(self)
    }
}
impl WorkerSessionBackend for LocalWorkerHost {
    fn require_process_health(self: Box<Self>) -> Box<dyn WorkerSessionBackend> {
        Box::new(LocalWorkerHost::require_process_health(*self))
    }
    fn health_observation(&self) -> WorkerHostObservation {
        WorkerHostObservation::new(LocalWorkerHost::health_observation(self))
    }
    fn follow_health_profile(
        &self,
        profile: Option<ProfileView>,
        baseline: Option<Duration>,
    ) -> BoxFuture<'static, ()> {
        Box::pin(LocalWorkerHost::follow_health_profile(
            self, profile, baseline,
        ))
    }
    fn serve<'a>(
        self: Box<Self>,
        io: LocalWorkerIo,
        stop: BoxFuture<'a, ()>,
    ) -> BoxFuture<'a, Result<(), tonic::transport::Error>> {
        Box::pin(LocalWorkerHost::serve(*self, io, stop))
    }
}
impl WorkerHostObserver for HostObservation {
    fn active_calls(&self) -> Option<u32> {
        HostObservation::active_calls(self)
    }
    fn fault_observation(&self) -> WorkerFaultObservation {
        HostObservation::fault_observation(self)
    }
}

impl From<TransportRemote> for ReadOnlyRemote {
    fn from(remote: TransportRemote) -> Self {
        Self::new(remote)
    }
}
#[tonic::async_trait]
impl RemoteBackend for TransportRemote {
    fn with_faults(&self, faults: WorkerFaultObservation) -> ReadOnlyRemote {
        self.clone().with_fault_observation(faults).into()
    }
    fn with_migration(
        &self,
        package: String,
        schema: String,
    ) -> Result<ReadOnlyRemote, RemoteError> {
        self.clone()
            .with_state_migration(package, schema)
            .map(Into::into)
    }
    fn last_fault(&self) -> Option<WorkerFault> {
        TransportRemote::last_fault(self)
    }
    fn active_calls(&self) -> Option<u32> {
        TransportRemote::active_calls(self)
    }
    fn health_report(&self) -> Option<RuntimeHealthReport> {
        TransportRemote::health_report(self)
    }
    async fn wait_until_unavailable(&self) {
        TransportRemote::wait_until_unavailable(self).await
    }
    async fn supervise_health(&self) {
        TransportRemote::supervise_health(self).await
    }
    async fn follow_health_profile(
        &self,
        profile: Option<ProfileView>,
        baseline: Option<Duration>,
    ) {
        TransportRemote::follow_health_profile(self, profile, baseline).await
    }
    async fn manual_health_probe(&self, budget: Duration) -> Result<WorkerProbeState, RemoteError> {
        TransportRemote::manual_health_probe(self, budget).await
    }
    async fn invoke(
        &self,
        request: wire::InvokeRequest,
        deadline: Instant,
        cancelled: BoxFuture<'_, ()>,
    ) -> Result<String, RemoteError> {
        TransportRemote::invoke(self, request, deadline, cancelled).await
    }
    async fn invoke_stream(
        &self,
        request: wire::InvokeRequest,
        deadline: Instant,
        cancelled: BoxFuture<'_, ()>,
    ) -> Result<String, RemoteError> {
        TransportRemote::invoke_stream(self, request, deadline, cancelled).await
    }
    async fn invoke_measured(
        &self,
        request: wire::InvokeRequest,
        deadline: Instant,
        cancelled: BoxFuture<'_, ()>,
    ) -> Result<MeasuredText, RemoteError> {
        TransportRemote::invoke_measured(self, request, deadline, cancelled).await
    }
    async fn invoke_stateful_text(
        &self,
        request: wire::InvokeRequest,
        snapshot: StatefulTextSnapshot<'_>,
        deadline: Instant,
        cancelled: BoxFuture<'_, ()>,
    ) -> Result<StatefulTextReply, RemoteError> {
        TransportRemote::invoke_stateful_text(self, request, snapshot, deadline, cancelled).await
    }
    async fn invoke_validated<'a>(
        &'a self,
        request: wire::InvokeRequest,
        deadline: Instant,
        cancelled: BoxFuture<'a, ()>,
        validate: Box<dyn FnOnce(String) -> Result<(), RemoteError> + Send + 'a>,
    ) -> Result<(), RemoteError> {
        TransportRemote::invoke_validated(self, request, deadline, cancelled, validate).await
    }
    async fn restore_state(
        &self,
        snapshot: &WorkerStateSnapshot,
        deadline: Instant,
    ) -> Result<(), RemoteError> {
        TransportRemote::restore_state(self, snapshot, deadline).await
    }
    async fn migrate_state(
        &self,
        source: WorkerStateMigration<'_>,
        deadline: Instant,
    ) -> Result<MigratedWorkerState, RemoteError> {
        TransportRemote::migrate_state(self, source, deadline).await
    }
}

// 传输自身持有代次租约。取消会唤醒正在读写的 HTTP/2 连接，直到连接释放才完成排空。
struct GenerationIo {
    stream: LocalWorkerIo,
    cancelled: BoxFuture<'static, ()>,
    terminated: bool,
    _lease: super::ActiveSession,
}
impl GenerationIo {
    fn new(
        stream: LocalWorkerIo,
        generation: Arc<super::WorkerHostGeneration>,
    ) -> Result<Self, RemoteError> {
        let lease = generation.enter().ok_or(RemoteError::Unavailable)?;
        Ok(Self {
            stream,
            cancelled: Box::pin(async move {
                generation.cancelled().await;
                // Keep transport for the accepted invocation's 200ms Cancel/ack.
                tokio::time::sleep(
                    crate::worker_host::remote::CANCEL_LIMIT + Duration::from_millis(100),
                )
                .await;
            }),
            terminated: false,
            _lease: lease,
        })
    }
    fn check(&mut self, cx: &mut std::task::Context<'_>) -> std::io::Result<()> {
        if self.terminated || self.cancelled.as_mut().poll(cx).is_ready() {
            self.terminated = true;
            Err(std::io::Error::new(
                std::io::ErrorKind::BrokenPipe,
                "worker host generation closed",
            ))
        } else {
            Ok(())
        }
    }
}
impl tokio::io::AsyncRead for GenerationIo {
    fn poll_read(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &mut tokio::io::ReadBuf<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        let this = self.get_mut();
        this.check(cx)?;
        std::pin::Pin::new(&mut this.stream).poll_read(cx, buf)
    }
}
impl tokio::io::AsyncWrite for GenerationIo {
    fn poll_write(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &[u8],
    ) -> std::task::Poll<std::io::Result<usize>> {
        let this = self.get_mut();
        this.check(cx)?;
        std::pin::Pin::new(&mut this.stream).poll_write(cx, buf)
    }
    fn poll_flush(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        let this = self.get_mut();
        this.check(cx)?;
        std::pin::Pin::new(&mut this.stream).poll_flush(cx)
    }
    fn poll_shutdown(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        let this = self.get_mut();
        this.check(cx)?;
        std::pin::Pin::new(&mut this.stream).poll_shutdown(cx)
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/plugin/worker_host/contracts.rs"]
mod tests;
