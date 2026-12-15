//! 已验签 Worker 工件的隔离启动与本机协议监督。

use crate::executor::WorkerCandidate;
use crate::executor::WorkerProcessObservation;
#[cfg(any(target_os = "linux", target_os = "macos"))]
use crate::executor::unix_worker::{PreparedWorker, new_nonce};
#[cfg(windows)]
use crate::executor::windows_worker::{PreparedWorker, new_nonce};
use crate::executor::{
    WorkerTermination,
    worker_termination::{StopSignal, TerminationReport},
};
use agent_plugin_package::PluginManifestExt as _;
use configuration_and_feature_flags_contracts::config::ConfigSnapshot;
use configuration_and_feature_flags_contracts::services::ProfileView;
use core_runtime_services::worker_host::{
    InterruptedInvocation, WorkerHostService,
    remote::{
        MigratedWorkerState, ReadOnlyRemote, RemoteError, RemoteHealthConfig, WorkerStateMigration,
        WorkerStateSnapshot,
    },
    rpc::{ReadOnlyWorker, WorkerHostObservation, WorkerReadError},
};
use plugin_framework_contracts::plugin_management::{
    PermissionSet, PluginRouting, ReplacePolicy, RuntimeKind, StateMigration,
};
use std::{
    future::Future,
    io,
    path::Path,
    sync::{Arc, OnceLock},
    time::Duration,
};
use thiserror::Error;
use tokio::{
    sync::{oneshot, watch},
    task::JoinHandle,
};

#[derive(Debug, Error)]
pub enum WorkerProcessError {
    #[error("the package does not contain a Worker for this platform")]
    WrongArtifact,
    #[error("the process sandbox cannot grant the Worker Manifest permissions")]
    UnsupportedPermissions,
    #[error("native isolated Worker launch is unavailable on this platform")]
    IsolationUnavailable,
    #[error("the isolated Worker executor service is unavailable")]
    ServiceUnavailable,
    #[error("the isolated Worker host configuration was rejected")]
    HostConfiguration,
    #[error(transparent)]
    Candidate(#[from] crate::executor::WorkerCandidateError),
    #[error(transparent)]
    Process(#[from] io::Error),
}

#[derive(Clone, Copy)]
pub enum WorkerInvocationMode {
    TextTool,
    StatefulTextTool,
    ModelProvider,
    MemoryRanker,
    ArtifactExecutor,
}

pub enum WorkerStateStartup {
    Legacy,
    Restore(WorkerStateSnapshot),
    Candidate,
}

/// 保持监督和进程生命周期绑定。调用方应在分发路由前等待探测并提升候选。
#[must_use]
pub struct RunningWorker {
    candidate: WorkerCandidate,
    stop: Arc<StopSignal>,
    supervisor: JoinHandle<io::Result<()>>,
    remote: Arc<OnceLock<ReadOnlyRemote>>,
    authenticated: watch::Receiver<bool>,
    restore_ready: Option<oneshot::Sender<()>>,
    process_observation: WorkerProcessObservation,
    host_observation: WorkerHostObservation,
    termination: WorkerTermination,
}

impl RunningWorker {
    /// 启动签名包所绑定的工件。目录必须由可信宿主控制，专属 DACL 在暂存时设置。
    /// 生命周期守卫保留到子进程与 IPC 完成清理，启动调用取消时同样生效。
    #[allow(clippy::too_many_arguments)]
    pub fn launch_verified(
        worker_host: &WorkerHostService,
        router: &mut dyn PluginRouting,
        package: &dyn plugin_framework_contracts::plugin_management::PackageView,
        worker_data_dir: &Path,
        host_adapter: impl ReadOnlyWorker,
        report_interruption: impl Fn(InterruptedInvocation) + Send + Sync + 'static,
        profile: &ConfigSnapshot,
        p95_baseline: Option<Duration>,
        probe: impl Future<Output = Result<(), WorkerReadError>> + Send + 'static,
        lifetime_guard: impl Send + 'static,
        invocation_mode: Option<WorkerInvocationMode>,
    ) -> Result<Self, WorkerProcessError> {
        Self::launch_pinned(
            worker_host,
            router,
            package,
            worker_data_dir,
            host_adapter,
            report_interruption,
            profile,
            p95_baseline,
            probe,
            lifetime_guard,
            invocation_mode,
            WorkerStateStartup::Legacy,
            None,
            || Ok(()),
        )
    }

    /// 初始快照只交给通过签名 Schema 校验的控制 Worker，健康参数跟随持久发布。
    #[allow(clippy::too_many_arguments)]
    pub fn launch_verified_with_live_profile(
        worker_host: &WorkerHostService,
        router: &mut dyn PluginRouting,
        package: &dyn plugin_framework_contracts::plugin_management::PackageView,
        worker_data_dir: &Path,
        host_adapter: impl ReadOnlyWorker,
        report_interruption: impl Fn(InterruptedInvocation) + Send + Sync + 'static,
        profile: impl Into<ProfileView>,
        p95_baseline: Option<Duration>,
        probe: impl Future<Output = Result<(), WorkerReadError>> + Send + 'static,
        lifetime_guard: impl Send + 'static,
        invocation_mode: Option<WorkerInvocationMode>,
        startup_state: WorkerStateStartup,
    ) -> Result<Self, WorkerProcessError> {
        let profile = profile.into();
        Self::launch_verified_with_live_profile_guarded(
            worker_host,
            router,
            package,
            worker_data_dir,
            host_adapter,
            report_interruption,
            profile,
            p95_baseline,
            probe,
            lifetime_guard,
            invocation_mode,
            startup_state,
            || Ok(()),
        )
    }

    /// 可信宿主在操作系统创建边界重新核对派发授权，许可覆盖实际创建。
    #[allow(clippy::too_many_arguments)]
    pub fn launch_verified_with_live_profile_guarded<Permit>(
        worker_host: &WorkerHostService,
        router: &mut dyn PluginRouting,
        package: &dyn plugin_framework_contracts::plugin_management::PackageView,
        worker_data_dir: &Path,
        host_adapter: impl ReadOnlyWorker,
        report_interruption: impl Fn(InterruptedInvocation) + Send + Sync + 'static,
        profile: impl Into<ProfileView>,
        p95_baseline: Option<Duration>,
        probe: impl Future<Output = Result<(), WorkerReadError>> + Send + 'static,
        lifetime_guard: impl Send + 'static,
        invocation_mode: Option<WorkerInvocationMode>,
        startup_state: WorkerStateStartup,
        acquire_creation_permit: impl FnOnce() -> io::Result<Permit>,
    ) -> Result<Self, WorkerProcessError> {
        let profile = profile.into();
        Self::launch_with_worker_host(
            worker_host,
            router,
            package,
            worker_data_dir,
            host_adapter,
            report_interruption,
            profile,
            p95_baseline,
            probe,
            lifetime_guard,
            invocation_mode,
            startup_state,
            acquire_creation_permit,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn launch_with_worker_host<Permit>(
        worker_host: &WorkerHostService,
        router: &mut dyn PluginRouting,
        package: &dyn plugin_framework_contracts::plugin_management::PackageView,
        worker_data_dir: &Path,
        host_adapter: impl ReadOnlyWorker,
        report_interruption: impl Fn(InterruptedInvocation) + Send + Sync + 'static,
        profile: impl Into<ProfileView>,
        p95_baseline: Option<Duration>,
        probe: impl Future<Output = Result<(), WorkerReadError>> + Send + 'static,
        lifetime_guard: impl Send + 'static,
        invocation_mode: Option<WorkerInvocationMode>,
        startup_state: WorkerStateStartup,
        acquire_creation_permit: impl FnOnce() -> io::Result<Permit>,
    ) -> Result<Self, WorkerProcessError> {
        let profile = profile.into();
        let snapshot = profile.current();
        Self::launch_pinned(
            worker_host,
            router,
            package,
            worker_data_dir,
            host_adapter,
            report_interruption,
            &snapshot,
            p95_baseline,
            probe,
            lifetime_guard,
            invocation_mode,
            startup_state,
            Some(profile),
            acquire_creation_permit,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn launch_pinned<Permit>(
        worker_host: &WorkerHostService,
        router: &mut dyn PluginRouting,
        package: &dyn plugin_framework_contracts::plugin_management::PackageView,
        worker_data_dir: &Path,
        host_adapter: impl ReadOnlyWorker,
        report_interruption: impl Fn(InterruptedInvocation) + Send + Sync + 'static,
        profile: &ConfigSnapshot,
        p95_baseline: Option<Duration>,
        probe: impl Future<Output = Result<(), WorkerReadError>> + Send + 'static,
        lifetime_guard: impl Send + 'static,
        invocation_mode: Option<WorkerInvocationMode>,
        startup_state: WorkerStateStartup,
        profile_updates: Option<ProfileView>,
        acquire_creation_permit: impl FnOnce() -> io::Result<Permit>,
    ) -> Result<Self, WorkerProcessError> {
        let package = agent_plugin_package::VerifiedPluginPackage::from_view(package)
            .ok_or(WorkerProcessError::HostConfiguration)?;
        let worker_host = WorkerHostService::clone(worker_host);
        let manifest = &package.plugin().manifest;
        if manifest.runtime_kind != RuntimeKind::Worker {
            return Err(WorkerProcessError::WrongArtifact);
        }
        if manifest.permissions != PermissionSet::default() {
            return Err(WorkerProcessError::UnsupportedPermissions);
        }
        #[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
        {
            let _ = (
                worker_host,
                router,
                worker_data_dir,
                host_adapter,
                report_interruption,
                profile,
                p95_baseline,
                probe,
                lifetime_guard,
                invocation_mode,
                startup_state,
                profile_updates,
                acquire_creation_permit,
            );
            Err(WorkerProcessError::IsolationUnavailable)
        }
        #[cfg(any(windows, target_os = "linux", target_os = "macos"))]
        {
            let migration_target = crate::executor::worker_migration::target(package)?;
            let needs_restore = !matches!(startup_state, WorkerStateStartup::Legacy);
            let candidate_restore = matches!(startup_state, WorkerStateStartup::Candidate);
            if (needs_restore
                && (!matches!(
                    invocation_mode,
                    None | Some(WorkerInvocationMode::StatefulTextTool)
                ) || migration_target.is_none()))
                || (!needs_restore
                    && matches!(
                        invocation_mode,
                        Some(WorkerInvocationMode::StatefulTextTool)
                    ))
            {
                return Err(WorkerProcessError::UnsupportedPermissions);
            }
            if let WorkerStateStartup::Restore(startup) = &startup_state {
                package
                    .files()
                    .find(|(path, _)| *path == package.plugin().manifest.state_schema)
                    .ok_or(agent_plugin_package::StateSchemaError::Missing)
                    .and_then(|(_, bytes)| agent_plugin_package::StateSchema::parse(bytes))
                    .and_then(|schema| schema.validate(&startup.state))
                    .map_err(|_| WorkerProcessError::HostConfiguration)?;
            }
            let enable_invocation = invocation_mode.is_some() || migration_target.is_some();
            use core_runtime_services::worker_host::{ResourceLimits, rpc::WorkerRpcConfig};
            let (name, artifact) = package.artifact();
            if let Some(mode) = invocation_mode {
                let capability_type = match mode {
                    WorkerInvocationMode::TextTool | WorkerInvocationMode::StatefulTextTool => {
                        "tool"
                    }
                    WorkerInvocationMode::ModelProvider => "provider",
                    WorkerInvocationMode::MemoryRanker => "memory",
                    WorkerInvocationMode::ArtifactExecutor => "executor",
                };
                let memory_ranker = matches!(mode, WorkerInvocationMode::MemoryRanker);
                if !matches!(manifest.capabilities.as_slice(), [declared]
                    if declared.capability_type == capability_type
                        && (!memory_ranker || (declared.name == "memory.rank" && declared.service_version == 1)))
                    || (memory_ranker
                        && (manifest.replace_policy != ReplacePolicy::Allowlisted
                            || manifest.state_migration != StateMigration::None))
                {
                    return Err(WorkerProcessError::UnsupportedPermissions);
                }
            }
            let expected = if cfg!(windows) {
                "worker.exe"
            } else {
                "worker"
            };
            if name != expected {
                return Err(WorkerProcessError::WrongArtifact);
            }
            let runtime = tokio::runtime::Handle::try_current().map_err(io::Error::other)?;
            router
                .bind_verified_package(package)
                .map_err(crate::executor::WorkerCandidateError::from)?;
            // 必选依赖不可用时，连工件暂存和操作系统隔离准备也不进入。
            router
                .preflight_candidate_start(&manifest.plugin_id, &manifest.plugin_version)
                .map_err(crate::executor::WorkerCandidateError::from)?;
            let config = WorkerRpcConfig {
                launch_nonce: new_nonce()?,
                plugin_id: manifest.plugin_id.clone(),
                plugin_version: manifest.plugin_version.clone(),
                host_api_range: manifest.host_api_range.clone(),
                protocol_version: manifest.protocol_version.clone(),
                capability_digest: manifest
                    .worker_capability_digest()
                    .map_err(|_| WorkerProcessError::HostConfiguration)?,
                capabilities: manifest
                    .capabilities
                    .iter()
                    .map(|entry| entry.name.clone())
                    .collect(),
                limits: ResourceLimits {
                    max_concurrency: usize::try_from(manifest.resources.concurrency)
                        .map_err(io::Error::other)?,
                    max_fuel: manifest.resources.fuel,
                    max_deadline_ms: manifest.resources.deadline_seconds.saturating_mul(1000),
                },
            };
            let process = PreparedWorker::start(
                worker_data_dir,
                artifact,
                &config,
                manifest.resources.memory_bytes,
                enable_invocation,
                acquire_creation_permit,
            )
            .map_err(|error| {
                if error.kind() == io::ErrorKind::Unsupported {
                    WorkerProcessError::IsolationUnavailable
                } else {
                    WorkerProcessError::Process(error)
                }
            })?;
            let outbound_config = enable_invocation.then(|| (invocation_mode, config.clone()));
            let (outbound_ready, outbound_signal) = oneshot::channel();
            let (outbound_ready, restore_ready) = if candidate_restore {
                (None, Some(outbound_ready))
            } else {
                (Some(outbound_ready), None)
            };
            let (authenticated_signal, authenticated) = watch::channel(false);
            let startup_probe = async move {
                if enable_invocation {
                    outbound_signal.await.map_err(|_| WorkerReadError)?;
                }
                probe.await
            };
            let host = worker_host.open_candidate(
                config,
                host_adapter,
                report_interruption,
                profile,
                p95_baseline,
                startup_probe,
            );
            let mut host = host
                .map_err(|_| WorkerProcessError::HostConfiguration)?
                .require_process_health();
            let host_observation = host.health_observation();
            let faults = host_observation.fault_observation();
            let control_health = host.follow_health_profile(profile_updates.clone(), p95_baseline);
            let candidate = WorkerCandidate::start_verified_package(router, package, &mut host)?;
            let (stop, mut stop_rx) = oneshot::channel();
            let stop = Arc::new(StopSignal::new(stop));
            let (finished, completed) = watch::channel(None);
            let termination = WorkerTermination::new(&stop, completed);
            let remote = Arc::new(OnceLock::new());
            let outbound = Arc::clone(&remote);
            let health = RemoteHealthConfig::from_published_profile(profile, p95_baseline);
            let process_observation = WorkerProcessObservation::default();
            let observe = process_observation.clone();
            let supervisor = runtime.spawn(async move {
                // 最先创建，确保局部 IPC、工件与生命周期守卫全部退出后才公布收束结果。
                let mut termination = TerminationReport::new(finished);
                let _guard = lifetime_guard;
                let prepared = process;
                let Some((pipe, mut process, invocation)) = prepared
                    .accept(
                        &mut stop_rx,
                        Duration::from_secs(10),
                        Some(&mut termination),
                    )
                    .await?
                else {
                    return Ok(());
                };
                let _lifetime = observe.bind(process.resource_source(), process.artifact_bytes());
                let (stop_outbound, outbound_stopped) = oneshot::channel::<()>();
                let control = host.serve(pipe, async {
                    tokio::select! {
                        _ = &mut stop_rx => {}
                        _ = outbound_stopped => {}
                        _ = process.wait() => {
                            tracing::warn!(
                                target: crate::LOG_TARGET,
                                "sandbox_worker_exited_before_stop"
                            );
                            faults.record_unattributed_disconnect()
                        }
                    }
                });
                let invocation = async {
                    if let (Some(listener), Some((mode, config))) = (invocation, outbound_config) {
                        let timeout = Duration::from_secs(10);
                        let (io, disconnected) = listener.connect(timeout).await?.observe_drop();
                        let connect_mode = match mode {
                            Some(
                                WorkerInvocationMode::TextTool
                                | WorkerInvocationMode::MemoryRanker
                                | WorkerInvocationMode::ArtifactExecutor,
                            ) => core_runtime_services::worker_host::RemoteConnectMode::Monitored {
                                health,
                                model_input: false,
                            },
                            Some(WorkerInvocationMode::ModelProvider) => {
                                core_runtime_services::worker_host::RemoteConnectMode::Monitored {
                                    health,
                                    model_input: true,
                                }
                            }
                            Some(WorkerInvocationMode::StatefulTextTool) => {
                                core_runtime_services::worker_host::RemoteConnectMode::Stateful {
                                    health,
                                }
                            }
                            None if needs_restore => {
                                core_runtime_services::worker_host::RemoteConnectMode::PendingState
                            }
                            None => {
                                core_runtime_services::worker_host::RemoteConnectMode::Migration
                            }
                        };
                        let peer = worker_host
                            .connect(io, config, timeout, connect_mode)
                            .await
                            .map_err(io::Error::other)?
                            .with_fault_observation(faults.clone());
                        let peer = match migration_target {
                            Some((package, schema)) => peer
                                .with_state_migration(package, schema)
                                .map_err(io::Error::other)?,
                            None => peer,
                        };
                        if let WorkerStateStartup::Restore(snapshot) = &startup_state {
                            // 只有完全匹配恢复回执后才允许入站监督器发布 Ready。
                            peer.restore_state(snapshot, tokio::time::Instant::now() + timeout)
                                .await
                                .map_err(io::Error::other)?;
                        }
                        outbound.set(peer.clone()).map_err(|_| {
                            io::Error::other("Worker invocation was already initialized")
                        })?;
                        let _ = authenticated_signal.send(true);
                        if let Some(ready) = outbound_ready {
                            let _ = ready.send(());
                        }
                        tokio::select! {
                            _ = disconnected => {
                                tracing::warn!(
                                    target: crate::LOG_TARGET,
                                    "sandbox_worker_invocation_disconnected"
                                );
                                faults.record_unattributed_disconnect()
                            }
                            () = peer.wait_until_unavailable() => {}
                            () = peer.supervise_health() => {}
                            () = peer.follow_health_profile(profile_updates, p95_baseline) => {}
                        }
                        return Ok(());
                    }
                    std::future::pending::<io::Result<()>>().await
                };
                let result = drain_worker_channels(
                    async { control.await.map_err(io::Error::other) },
                    invocation,
                    control_health,
                    stop_outbound,
                )
                .await;
                let cleanup = process.terminate_and_wait().await;
                termination.record_release(&cleanup);
                cleanup.and(result)
            });
            Ok(Self {
                candidate,
                stop,
                supervisor,
                remote,
                authenticated,
                restore_ready,
                process_observation,
                host_observation,
                termination,
            })
        }
    }

    pub fn candidate(&self) -> &WorkerCandidate {
        &self.candidate
    }

    pub fn process_observation(&self) -> WorkerProcessObservation {
        self.process_observation.clone()
    }

    pub fn host_observation(&self) -> WorkerHostObservation {
        self.host_observation.clone()
    }

    pub fn termination(&self) -> WorkerTermination {
        self.termination.clone()
    }

    pub fn remote(&self) -> Option<ReadOnlyRemote> {
        self.is_ready()
            .then(|| self.remote.get().cloned())
            .flatten()
    }

    /// Wait for the selected startup milestone and retire the process on failure.
    pub async fn complete_startup(self, awaiting_restore: bool) -> std::io::Result<Self> {
        if awaiting_restore {
            if let Err(error) = self.wait_for_state_channel().await {
                let _ = self.stop().await;
                return Err(std::io::Error::other(error));
            }
        } else {
            let readiness = self.candidate().wait_for_startup().await;
            if readiness != core_runtime_services::worker_host::rpc::WorkerReadiness::Ready {
                let outcome = self.stop().await.err().map(|error| error.kind());
                return Err(std::io::Error::other(format!(
                    "isolated Worker failed its startup handshake or probe ({readiness:?}, {outcome:?})"
                )));
            }
        }
        Ok(self)
    }

    /// 候选仅凭双向认证获得状态准备通道。普通 Invoke 在此阶段仍不可用。
    pub async fn wait_for_state_channel(&self) -> Result<(), RemoteError> {
        if self.restore_ready.is_none() {
            return Err(RemoteError::PermissionDenied);
        }
        let mut authenticated = self.authenticated.clone();
        authenticated
            .wait_for(|ready| *ready)
            .await
            .map(drop)
            .map_err(|_| RemoteError::Unavailable)
    }

    fn state_remote(&self) -> Option<ReadOnlyRemote> {
        if self.restore_ready.is_some() && !self.supervisor.is_finished() {
            self.remote.get().cloned()
        } else {
            self.remote()
        }
    }

    /// 将已绑定的来源状态交给候选转换，返回供应用层独立验证的字节。
    pub async fn migrate_state(
        &self,
        request: WorkerStateMigration<'_>,
        deadline: tokio::time::Instant,
    ) -> Result<MigratedWorkerState, RemoteError> {
        self.state_remote()
            .ok_or(RemoteError::Unavailable)?
            .migrate_state(request, deadline)
            .await
    }

    /// 控制型升级候选先转换，再恢复校验过的目标快照，最后才可切流。
    pub async fn restore_state(
        &mut self,
        snapshot: &WorkerStateSnapshot,
        deadline: tokio::time::Instant,
    ) -> Result<(), RemoteError> {
        if self.restore_ready.is_none() {
            return Err(RemoteError::PermissionDenied);
        }
        self.state_remote()
            .ok_or(RemoteError::Unavailable)?
            .restore_state(snapshot, deadline)
            .await?;
        if let Some(ready) = self.restore_ready.take() {
            ready.send(()).map_err(|_| RemoteError::Unavailable)?;
        }
        let observed = tokio::time::timeout_at(deadline, self.candidate.wait_for_startup())
            .await
            .map_err(|_| RemoteError::Timeout)?;
        if observed != core_runtime_services::worker_host::rpc::WorkerReadiness::Ready {
            return Err(RemoteError::Unavailable);
        }
        Ok(())
    }

    /// 就绪状态必须来自仍在运行的监督任务。
    pub fn is_ready(&self) -> bool {
        self.candidate.current_readiness()
            == core_runtime_services::worker_host::rpc::WorkerReadiness::Ready
            && !self.supervisor.is_finished()
    }

    /// 等待启动收束并记录最终状态；成功路径的日志同样适用于联调定位启动卡住。
    pub async fn wait_for_startup_result(&self) {
        let readiness = self.candidate.wait_for_startup().await;
        if readiness == core_runtime_services::worker_host::rpc::WorkerReadiness::Ready {
            tracing::info!(target: crate::LOG_TARGET, "sandbox_worker_startup_ready");
        } else {
            tracing::warn!(target: crate::LOG_TARGET, "sandbox_worker_startup_not_ready");
        }
    }

    /// 可跨线程检查同一进程和连接，不延长进程生命周期。
    pub fn readiness_check(&self) -> impl Fn() -> bool + Send + Sync + 'static + use<> {
        let readiness = self.candidate.readiness_observer();
        let supervisor = self.supervisor.abort_handle();
        move || {
            *readiness.borrow() == core_runtime_services::worker_host::rpc::WorkerReadiness::Ready
                && !supervisor.is_finished()
        }
    }

    /// 停止接纳，在传输层收束活动调用，随后释放独立进程及其暂存工件。
    pub async fn stop(self) -> io::Result<()> {
        self.stop.request();
        self.supervisor.await.map_err(io::Error::other)?
    }
}

async fn drain_worker_channels(
    control: impl Future<Output = io::Result<()>>,
    invocation: impl Future<Output = io::Result<()>>,
    control_health: impl Future<Output = ()>,
    stop_outbound: oneshot::Sender<()>,
) -> io::Result<()> {
    tokio::pin!(control);
    tokio::select! {
        result = &mut control => result,
        result = invocation => {
            let _ = stop_outbound.send(());
            let drained = control.await;
            result.and(drained)
        },
        () = control_health => unreachable!("configuration observation does not shut down a Worker"),
    }
}

#[cfg(test)]
#[path = "../../tests/unit/executor/worker_process.rs"]
mod tests;
