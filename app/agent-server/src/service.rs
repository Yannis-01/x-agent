//! 本机用户服务的进程装配、端口和实例锁。

use self::builtin_runtime::BuiltinRuntime;
use self::credential_jobs::{CredentialJobsPlugin, CredentialJobsService};
use self::file_maintenance::{FileMaintenancePlugin, FileMaintenanceService};
use self::scheduler_plugin::{DrainError, LaunchScheduler, SchedulerPlugin, SchedulerService};
use crate::observability::storage_metrics::{
    StorageTelemetryPlugin, StorageTelemetryService, WriteTelemetrySink, default_write_telemetry,
};
use crate::observability::tool_metrics::{
    ToolTelemetryPlugin, ToolTelemetryService, ToolTelemetrySink, default_tool_telemetry,
};
use crate::{InstalledPluginInventory, ServerState, router_with_transport};
use agent_config::{Profile, Runtime, Transport};
use agent_contracts::PluginId;
use agent_kernel::{CheckpointSealKey, KernelModelProvider, KernelTextGateway};
use agent_plugin_manager::TrustedKeyRing;
use agent_storage_sqlite::{SessionDeletionFence, SqliteStore, StorageError};
use axum::{Extension, middleware};
use cordis_kernel::{FiberState, Service};
use std::{
    fs::{self, File, OpenOptions},
    future::Future,
    io,
    net::SocketAddr,
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::{net::TcpListener, sync::watch};

mod access;
mod attachment_scheduler;
mod audit_retention;
mod backup_catalog;
mod backup_recovery;
mod backup_scheduler;
mod builtin_persistence;
mod builtin_reattachment;
pub(crate) mod builtin_runtime;
pub use builtin_persistence::{
    BuiltinPersistenceAction, BuiltinPersistencePhase, BuiltinPersistencePreview,
    BuiltinPersistenceStatus, BuiltinPluginStatus, BuiltinPluginTarget,
    builtin_persistence_receipt, builtin_persistence_status, builtin_plugin_receipt,
    builtin_plugin_status, confirm_builtin_persistence, confirm_builtin_plugin,
    preview_builtin_persistence, preview_builtin_plugin,
};
pub(crate) mod backup_status;
mod backup_timing;
mod cooperative_jobs;
mod credential_jobs;
mod credential_revocation;
pub(crate) mod critical_kernel;
pub(crate) mod critical_policy;
mod critical_services;
mod desktop_delivery;
mod diagnostics;
mod edge_plugin;
mod file_maintenance;
mod hot_profile;
pub(crate) mod maintenance_credentials;
pub(crate) mod maintenance_notice;
mod manual_backup;
pub(crate) mod manual_health;
pub(crate) mod model_credentials;
mod online_provider;
pub(crate) mod operator_maintenance;
mod plugin_admin_recovery;
mod plugin_emergency;
mod plugin_state_init;
pub use plugin_state_init::initialize_local_worker_state;
pub(crate) mod plugin_admin_runtime;
mod plugin_supervision;
mod rate_limit;
mod runtime_maintenance;
mod runtime_plugins;
mod scoped_operator_token;
mod session_recovery;
pub use session_recovery::confirm_local_session_recovery;
mod scheduler_plugin;
mod shutdown;
mod snapshot_worker;
mod startup_resources;
mod status_file;
pub(crate) mod stop_control;
pub(crate) mod worker_health;
mod worker_startup;
pub use worker_startup::{InstalledWorkerRuntime, WorkerBinding};
mod ui;
pub(crate) mod wasi_memory;
pub(crate) mod wasi_online;
mod wasi_tool;

#[cfg(test)]
#[path = "../tests/unit/service/tests.rs"]
mod tests;

pub(crate) use access::{LocalAccess, TrustedPluginOperator};
pub(crate) use credential_revocation::CanLogout;
pub(crate) use diagnostics::Available as DiagnosticsAvailable;
pub(crate) use shutdown::{ShutdownSignal, wait_for_shutdown};
pub use status_file::{ReasonCode, ServiceState, ServiceStatus, StatusFile};

#[derive(Default)]
struct TrustedStartupPlugins {
    package_trust: Option<TrustedKeyRing>,
    policy_rules: Vec<agent_plugins_policy::PolicyRule>,
    write_telemetry: Option<WriteTelemetrySink>,
    tool_telemetry: Option<ToolTelemetrySink>,
}

/// 持有监听端口和数据目录的实例锁。先恢复已提交状态，再处理请求。
pub struct LocalService {
    state: ServerState,
    snapshot_wake: Arc<tokio::sync::Notify>,
    data_dir: PathBuf,
    listener: TcpListener,
    instance_lock: Arc<File>,
    runtime: BuiltinRuntime,
    transport: Transport,
    bucket: rate_limit::TokenBucket,
    status_file: StatusFile,
    maintenance: bool,
    builtin_reattachment: Option<builtin_persistence::PendingReattachment>,
    verified_backup_recovery_started: Option<Instant>,
    startup_recovery_summary: Option<crate::persistence::RecoverySummary>,
    maintenance_notice: Option<maintenance_notice::MaintenanceNotice>,
    managed_maintenance_credentials: bool,
    managed_plugin_emergency_publisher: Option<Arc<scoped_operator_token::PublishOperatorToken>>,
    launcher_credential_renewals: Vec<Arc<credential_jobs::PublishLauncherCredential>>,
    desktop_notifications: bool,
    backup: Option<backup_scheduler::BackupScheduler>,
    backup_status: backup_status::BackupStatus,
    runtime_profile: Runtime,
    hot_profile: Option<hot_profile::HotProfile>,
    manual_model_probe: Option<agent_plugins_model::LoopbackModelProbe>,
    startup_profile_publication: Option<agent_config::PublishedProfile>,
    plugin_inventory: Option<InstalledPluginInventory>,
    installed_worker: Option<InstalledWorkerRuntime>,
    plugin_admin: Option<plugin_admin_runtime::PluginAdminRuntime>,
    wasi_memory: Option<Arc<crate::wasi_memory::WasiMemory>>,
    wasi_online: Option<wasi_online::WasiOnline>,
    artifact_gateway: crate::ArtifactGateway,
    checkpoint_key: Option<CheckpointSealKey>,
    deletion_fence: SessionDeletionFence,
}

type PersistenceService = SqliteStore;

fn bind_static_provider_admission<P>(
    state: &mut ServerState,
    provider: &P,
    is_active: fn(&P) -> bool,
) where
    P: KernelModelProvider + Clone + 'static,
{
    if provider.pins_dispatch_configuration() {
        let identity = provider.approval_provider_identity();
        let provider = provider.clone();
        state.admission_provider = Some(Arc::new(move || {
            if is_active(&provider) {
                identity.clone()
            } else {
                None
            }
        }));
    }
}

impl LocalService {
    pub(super) fn published_profile(&self) -> Option<agent_config::PublishedProfile> {
        self.hot_profile
            .as_ref()
            .map(hot_profile::HotProfile::publication)
            .or_else(|| self.startup_profile_publication.clone())
    }

    /// 获取在服务发布就绪前装配的写入入口。维护模式保留默认拒绝网关。
    pub fn artifact_gateway(&self) -> crate::ArtifactGateway {
        self.artifact_gateway.clone()
    }

    /// 启动器参数或凭据校验失败时发布结果，已运行的进程持锁时保留其状态。
    pub fn record_failed_launch(data_dir: &Path, reason: ReasonCode) -> io::Result<()> {
        if !matches!(
            reason,
            ReasonCode::InvalidConfiguration | ReasonCode::InvalidCredential
        ) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "not a launch validation error",
            ));
        }
        let _lock = lock_data_dir(data_dir)?;
        StatusFile::new(data_dir).publish(reason).map(|_| ())
    }

    pub async fn open(data_dir: &Path, addr: SocketAddr, bearer: &str) -> io::Result<Self> {
        Self::open_with_profile(data_dir, addr, bearer, &Profile::default()).await
    }

    /// 将校验后的本机 Profile 应用到传输能力与 SQLite 快照策略。
    pub async fn open_with_profile(
        data_dir: &Path,
        addr: SocketAddr,
        bearer: &str,
        profile: &Profile,
    ) -> io::Result<Self> {
        Self::open_configured(
            data_dir,
            addr,
            bearer,
            profile,
            TrustedStartupPlugins::default(),
            async |_: &mut Self| Ok(()),
            |_| Ok(()),
        )
        .await
    }

    /// 受信任启动器可为此服务实例显式启用附加能力规则。
    pub async fn open_with_policy_rules(
        data_dir: &Path,
        addr: SocketAddr,
        bearer: &str,
        profile: &Profile,
        package_trust: Option<TrustedKeyRing>,
        rules: Vec<agent_plugins_policy::PolicyRule>,
    ) -> io::Result<Self> {
        agent_plugins_policy::PolicyRules::new(rules.iter().cloned())
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error))?;
        Self::open_configured(
            data_dir,
            addr,
            bearer,
            profile,
            TrustedStartupPlugins {
                package_trust,
                policy_rules: rules,
                ..Default::default()
            },
            async |_: &mut Self| Ok(()),
            |_| Ok(()),
        )
        .await
    }

    /// 在服务就绪前打开本机插件安装库，使用发行构建提供的信任根。
    pub async fn open_with_installed_plugins(
        data_dir: &Path,
        addr: SocketAddr,
        bearer: &str,
        profile: &Profile,
        plugin_trust: TrustedKeyRing,
    ) -> io::Result<Self> {
        Self::open_with_launcher(data_dir, addr, bearer, profile, plugin_trust, |_| Ok(())).await
    }

    /// 持有数据目录锁时完成可信启动器的凭据装配，随后发布服务就绪状态。
    pub async fn open_with_launcher(
        data_dir: &Path,
        addr: SocketAddr,
        bearer: &str,
        profile: &Profile,
        plugin_trust: TrustedKeyRing,
        prepare_credentials: impl FnOnce(&Self) -> io::Result<()>,
    ) -> io::Result<Self> {
        Self::open_with_runtime(
            data_dir,
            addr,
            bearer,
            profile,
            plugin_trust,
            async |_: &mut Self| Ok(()),
            prepare_credentials,
        )
        .await
    }

    /// 可信启动器的运行时准备在写凭据、提交队列恢复和发布就绪状态之前执行。
    pub async fn open_with_runtime(
        data_dir: &Path,
        addr: SocketAddr,
        bearer: &str,
        profile: &Profile,
        plugin_trust: TrustedKeyRing,
        prepare_runtime: impl AsyncFnOnce(&mut Self) -> io::Result<()>,
        prepare_credentials: impl FnOnce(&Self) -> io::Result<()>,
    ) -> io::Result<Self> {
        Self::open_configured(
            data_dir,
            addr,
            bearer,
            profile,
            TrustedStartupPlugins {
                package_trust: Some(plugin_trust),
                ..Default::default()
            },
            prepare_runtime,
            prepare_credentials,
        )
        .await
    }

    async fn open_configured(
        data_dir: &Path,
        addr: SocketAddr,
        bearer: &str,
        profile: &Profile,
        plugins: TrustedStartupPlugins,
        prepare_runtime: impl AsyncFnOnce(&mut Self) -> io::Result<()>,
        prepare_credentials: impl FnOnce(&Self) -> io::Result<()>,
    ) -> io::Result<Self> {
        if !addr.ip().is_loopback() || !profile.transport.bind.contains(&addr.ip()) {
            let _ = Self::record_failed_launch(data_dir, ReasonCode::InvalidConfiguration);
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "local service requires loopback",
            ));
        }
        if bearer.is_empty() || !bearer.bytes().all(|byte| byte.is_ascii_graphic()) {
            let _ = Self::record_failed_launch(data_dir, ReasonCode::InvalidCredential);
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "missing or invalid local bearer credential",
            ));
        }

        let data_dir = std::path::absolute(data_dir)?;
        let database_path = data_dir.join("db").join("codeagent.sqlite");
        let backup_directory = data_dir.join("backups");
        let service_data_dir = data_dir.clone();
        let backup_profile = profile.backup.clone();
        let backup_status = backup_status::BackupStatus::default();
        let snapshot_wake = Arc::new(tokio::sync::Notify::new());
        let sqlite_snapshot_wake = snapshot_wake.clone();
        let recovered_backup_status = backup_status.clone();
        let runtime_profile = profile.runtime.clone();
        let bearer = bearer.to_owned();
        let transport = profile.transport.clone();
        let bucket = rate_limit::TokenBucket::new(&profile.rate_limit)?;
        let snapshot_events = profile.storage.snapshot_fact_threshold;
        let snapshot_bytes = profile.storage.snapshot_size_threshold_bytes;
        let queue_limit = usize::from(profile.session.queue_limit);
        let read_connections = usize::from(profile.storage.sqlite_read_connections);
        let open_path = database_path.clone();
        let migration_backups = backup_directory.clone();
        let (store, verified_backup_recovery_started, instance_lock, status_file, plugin_inventory, listener, deletion_fence, builtin_reattachment) = tokio::task::spawn_blocking(move || {
            let instance_lock = lock_data_dir(&data_dir)?;
            let status = StatusFile::new(&data_dir);
            // 独立停用记录先于监听、插件库、SQLite 和备份访问。
            let reattachment = builtin_persistence::check_startup(&data_dir, &open_path)
                .inspect_err(|_| report_status(&status, ReasonCode::BuiltinPersistenceUnavailable))?;
            // 端口冲突时仍持有实例锁，并在迁移或恢复写入前终止启动。
            let listener = std::net::TcpListener::bind(addr)
                .and_then(|listener| {
                    listener.set_nonblocking(true)?;
                    Ok(listener)
                })
                .inspect_err(|_| report_status(&status, ReasonCode::ListenerUnavailable))?;
            let plugin_inventory = plugins.package_trust
                .map(|trust| InstalledPluginInventory::open(&data_dir, trust))
                .transpose()
                .map_err(|_| {
                    report_status(&status, ReasonCode::InvalidConfiguration);
                    io::Error::other("could not open installed plugin inventory")
                })?;
            let db_dir = data_dir.join("db");
            fs::create_dir_all(&db_dir)?;
            let deletion_fence = backup_recovery::open_deletion_fence(&db_dir)
                .inspect_err(|_| report_status(&status, ReasonCode::StorageUnavailable))?;
            let opened = if reattachment.is_some() {
                backup_recovery::open_present_primary(&open_path, read_connections, &migration_backups)
            } else {
                backup_recovery::open_expected_primary(&open_path, read_connections, &migration_backups, &deletion_fence)
            }
                .and_then(|store| store.with_snapshot_thresholds(snapshot_events, snapshot_bytes).map_err(io::Error::other))
                .and_then(|store| store.with_queue_limit(queue_limit).map_err(io::Error::other))
                .and_then(|store| store.with_snapshot_commit_notifier(move || sqlite_snapshot_wake.notify_one()).map_err(io::Error::other));
            match opened {
                Ok(store) => {
                    deletion_fence.backfill_from_primary(&store).map_err(io::Error::other)
                        .inspect_err(|_| report_status(&status, ReasonCode::StorageUnavailable))?;
                    Ok((store, None, instance_lock, status, plugin_inventory, listener, deletion_fence, reattachment))
                }
                Err(error) => {
                    if reattachment.is_none() && backup_recovery::is_recoverable_open_failure(&error) {
                        let started = Instant::now();
                        match backup_recovery::recover_with_deletion_fence(&data_dir, &deletion_fence) {
                            Ok(Some(recovered)) => {
                                // 维护副本为只读连接；主库及其 WAL/SHM 仍保留供人工检查。
                                tracing::info!(image = ?recovered.path.file_name(), "using verified backup for maintenance");
                                recovered_backup_status.record(recovered.manifest);
                                return Ok((recovered.store, Some(started), instance_lock, status, plugin_inventory, listener, deletion_fence, None));
                            }
                            Ok(None) => {}
                            Err(failure) => tracing::warn!(%failure, "could not open maintenance backup"),
                        }
                    }
                    report_status(&status, if reattachment.is_some() { ReasonCode::BuiltinPersistenceUnavailable } else { ReasonCode::StorageUnavailable });
                    Err(error)
                }
            }
        })
        .await
        .map_err(io::Error::other)??;
        let recovered = verified_backup_recovery_started.is_some();
        let backup_status = backup_status.with_deletion_fence(deletion_fence.clone());
        let listener = TcpListener::from_std(listener)
            .inspect_err(|_| report_status(&status_file, ReasonCode::ListenerUnavailable))?;
        let instance_lock = Arc::new(instance_lock);
        let recovery_lock = instance_lock.clone();
        let recovery_inventory = plugin_inventory.clone();
        let mut runtime = BuiltinRuntime::new().with_instance_lock(instance_lock.clone());
        let init = async {
            let store = if recovered {
                store
            } else {
                let telemetry = runtime
                    .mount_service::<_, StorageTelemetryService>(
                        StorageTelemetryPlugin,
                        plugins.write_telemetry.or_else(default_write_telemetry),
                    )
                    .await?;
                telemetry.attach(store.with_runtime_health())
            };
            let id = PluginId::from(PersistenceService::NAME);
            runtime
                .mount(id.clone(), agent_storage_sqlite::SqliteStoragePlugin, store)
                .await
                .map_err(io::Error::other)?;
            if runtime.settled_state(&id).await.map_err(io::Error::other)?
                != Some(FiberState::Active)
            {
                return Err(io::Error::other(
                    "SQLite Cordis service did not become active",
                ));
            }
            let persistence = runtime
                .service::<PersistenceService>()
                .map_err(io::Error::other)?;
            let store = persistence.as_ref().clone();
            let reader = runtime
                .mount_service::<_, crate::events::EventReadService>(
                    crate::events::EventReadPlugin,
                    persistence.clone(),
                )
                .await?;
            let messages = runtime
                .mount_service::<_, crate::session_messages::SessionMessageService>(
                    crate::session_messages::SessionMessagePlugin,
                    persistence.clone(),
                )
                .await?;
            // 诊断维护仍允许授权的只读目录查询，与持久事件使用相同的可信存储。
            let catalog = runtime
                .mount_service::<_, crate::session_catalog::SessionCatalogService>(
                    crate::session_catalog::SessionCatalogPlugin,
                    persistence.clone(),
                )
                .await?;
            let projection = runtime
                .mount_service::<_, crate::session_projection::SessionProjectionService>(
                    crate::session_projection::SessionProjectionPlugin,
                    persistence.clone(),
                )
                .await?;
            let export = runtime
                .mount_service::<_, crate::session_export::SessionExportService>(
                    crate::session_export::SessionExportPlugin,
                    persistence,
                )
                .await?;
            let recovery_evidence = runtime
                .mount_service::<_, agent_recovery::RecoveryEvidenceService>(
                    agent_recovery::RecoveryEvidencePlugin,
                    crate::persistence::SNAPSHOT_SCHEMA_VERSION.into(),
                )
                .await?;
            let mut state = ServerState::with_storage(store.clone());
            state.bind_verified_event_reader(reader);
            state.bind_session_messages(messages);
            state.bind_session_catalog(catalog);
            state.bind_session_projection(projection);
            state.bind_session_export(export);
            state.bind_recovery_evidence(recovery_evidence);
            let recovery = if recovered {
                None
            } else {
                Some(runtime_plugins::mount_recovery(&mut runtime, &mut state).await?)
            };
            let (mut state, maintenance, recovery_summary) =
                tokio::task::spawn_blocking(move || {
                    let _instance_lock = recovery_lock;
                    let Some(recovery) = recovery else {
                        return Ok((state, true, None));
                    };
                    // 局部回放异常只隔离对应 Session。主库级损坏仍进入全局维护。
                    let validation = runtime_plugins::synchronize_startup(&recovery);
                    match validation {
                        Ok(report) => {
                            if let Some(inventory) = &recovery_inventory {
                                inventory.project_installations(&store)?;
                                inventory.project_revocations(&store)?;
                                plugin_admin_recovery::run(&store, inventory)
                                    .map_err(io::Error::other)?;
                            }
                            Ok((state, false, Some(report)))
                        }
                        Err(StorageError::Recovery(_)) => Ok((state, true, None)),
                        Err(error) => Err(io::Error::other(error)),
                    }
                })
                .await
                .map_err(io::Error::other)??;
            state.auth_token = Some(bearer);
            if maintenance {
                // 只读恢复保留存储与诊断入口，业务插件退出。
                runtime_plugins::retire(&mut runtime).await?;
                state.disable_policy();
            } else {
                let telemetry = runtime
                    .mount_service::<_, ToolTelemetryService>(
                        ToolTelemetryPlugin,
                        plugins.tool_telemetry.or_else(default_tool_telemetry),
                    )
                    .await?;
                state.bind_tool_telemetry(telemetry);
                critical_services::mount_execution_services(
                    &mut runtime,
                    &mut state,
                    plugins.policy_rules,
                )
                .await?;
            }
            let startup_profile = if maintenance {
                None
            } else {
                let store = state.storage.clone().expect("startup mounted SQLite");
                let startup = profile.clone();
                let guard = instance_lock.clone();
                Some(
                    tokio::task::spawn_blocking(move || {
                        hot_profile::StartupProfile::prepare(store, startup, guard)
                    })
                    .await
                    .map_err(io::Error::other)??,
                )
            };
            if !maintenance {
                runtime_plugins::mount(
                    &mut runtime,
                    &mut state,
                    startup_profile
                        .as_ref()
                        .map(hot_profile::StartupProfile::publication),
                    &service_data_dir,
                    deletion_fence.clone(),
                )
                .await?;
                let devices = runtime
                    .mount_service::<_, crate::device_credentials::DeviceCredentials>(
                        crate::device_credentials::DeviceCredentialsPlugin,
                        instance_lock.clone(),
                    )
                    .await?;
                state.devices = Some(devices.as_ref().clone());
            }
            runtime
                .mount_service::<_, edge_plugin::EdgeService>(edge_plugin::EdgePlugin, ())
                .await?;
            Ok((state, maintenance, startup_profile, recovery_summary))
        }
        .await;
        match init {
            Ok((state, maintenance, startup_profile, recovery_summary)) => {
                let profile_publication = startup_profile
                    .as_ref()
                    .map(hot_profile::StartupProfile::publication);
                let bucket_and_profile = if let Some(profile) = profile_publication.as_ref() {
                    let effective = profile.current();
                    (|| {
                        let managed = runtime
                            .service::<agent_config::ProfileService>()
                            .map_err(io::Error::other)?;
                        let bucket = rate_limit::TokenBucket::new(&effective.profile.rate_limit)?
                            .with_managed_profile(managed)?;
                        Ok((bucket, effective.profile.runtime.clone()))
                    })()
                } else {
                    Ok((bucket, runtime_profile))
                };
                let (bucket, runtime_profile) = match bucket_and_profile {
                    Ok(result) => result,
                    Err(error) => {
                        let _ = runtime.shutdown().await;
                        report_status(&status_file, ReasonCode::RuntimeUnavailable);
                        return Err(error);
                    }
                };
                let mut service = Self {
                    state,
                    snapshot_wake,
                    data_dir: service_data_dir,
                    listener,
                    instance_lock,
                    runtime,
                    transport,
                    bucket,
                    status_file,
                    maintenance,
                    builtin_reattachment,
                    verified_backup_recovery_started,
                    startup_recovery_summary: recovery_summary,
                    maintenance_notice: None,
                    managed_maintenance_credentials: false,
                    managed_plugin_emergency_publisher: None,
                    launcher_credential_renewals: Vec::new(),
                    desktop_notifications: false,
                    backup: None,
                    backup_status,
                    runtime_profile,
                    hot_profile: None,
                    manual_model_probe: None,
                    startup_profile_publication: profile_publication,
                    plugin_inventory,
                    installed_worker: None,
                    plugin_admin: None,
                    wasi_memory: None,
                    wasi_online: None,
                    artifact_gateway: crate::ArtifactGateway::default(),
                    checkpoint_key: None,
                    deletion_fence,
                };
                if service.builtin_reattachment.is_some() && service.maintenance {
                    service
                        .abort_startup(ReasonCode::BuiltinPersistenceUnavailable)
                        .await;
                    return Err(io::Error::other(
                        "built-in SQLite reattachment requires the verified writable primary",
                    ));
                }
                let prepared_artifact = match service.prepare_artifacts().await {
                    Ok(prepared) => prepared,
                    Err(error) => {
                        service.abort_startup(ReasonCode::StorageUnavailable).await;
                        return Err(error);
                    }
                };
                if !service.maintenance
                    && let Err(error) = prepare_runtime(&mut service).await
                {
                    service.abort_startup(ReasonCode::RuntimeUnavailable).await;
                    return Err(error);
                }
                if let Err(error) = prepare_credentials(&service) {
                    // 凭据失败仍持有实例锁，发布失败时保留上次成功启动时间。
                    service.abort_startup(ReasonCode::InvalidCredential).await;
                    return Err(error);
                }
                if let Some(worker) = &service.installed_worker
                    && let Err(error) = worker.validate_ready()
                {
                    service.abort_startup(ReasonCode::RuntimeUnavailable).await;
                    return Err(error);
                }
                if let Some(admin) = &service.plugin_admin
                    && let Err(error) = admin.validate_ready().await
                {
                    service.abort_startup(ReasonCode::RuntimeUnavailable).await;
                    return Err(error);
                }
                if let Err(error) = service
                    .verify_startup_recovery(&backup_directory, recovered)
                    .await
                {
                    service.abort_startup(ReasonCode::RuntimeUnavailable).await;
                    return Err(error);
                }
                if !maintenance && service.maintenance {
                    if service.builtin_reattachment.is_some() {
                        service
                            .abort_startup(ReasonCode::BuiltinPersistenceUnavailable)
                            .await;
                        return Err(io::Error::other(
                            "built-in SQLite reattachment requires the verified writable primary",
                        ));
                    }
                    let retired = async {
                        runtime_plugins::retire(&mut service.runtime).await?;
                        critical_services::retire_execution_services(
                            &mut service.runtime,
                            &mut service.state,
                        )
                        .await
                    }
                    .await;
                    if let Err(error) = retired {
                        service.abort_startup(ReasonCode::RuntimeUnavailable).await;
                        return Err(error);
                    }
                }
                if let Err(error) = service.activate_prepared_runtime(prepared_artifact).await {
                    service.abort_startup(ReasonCode::RuntimeUnavailable).await;
                    return Err(error);
                }
                let snapshots = match service.snapshot_capture() {
                    Ok(snapshots) => snapshots,
                    Err(error) => {
                        service.abort_startup(ReasonCode::RuntimeUnavailable).await;
                        return Err(error);
                    }
                };
                service.backup =
                    service
                        .state
                        .storage
                        .clone()
                        .zip(snapshots)
                        .map(|(store, snapshots)| {
                            backup_scheduler::BackupScheduler::new(
                                store,
                                snapshots,
                                database_path,
                                backup_directory,
                                backup_profile,
                                service.backup_status.clone(),
                            )
                        });
                service.startup_profile_publication = None;
                if !service.maintenance
                    && let Some(profile) = startup_profile
                {
                    // 装配完成后原子提交启动 Profile 和恢复队列，再替换共享协调器。
                    let app = service.state.app.clone();
                    let committed = tokio::task::spawn_blocking(move || {
                        let mut shared = app
                            .lock()
                            .map_err(|_| io::Error::other("startup coordinator unavailable"))?;
                        let (profile, restored) = profile.commit()?;
                        *shared = restored;
                        Ok(profile)
                    })
                    .await
                    .map_err(io::Error::other)
                    .and_then(|result| result);
                    match committed {
                        Ok(mut profile) => {
                            let bound = service
                                .runtime
                                .service::<agent_config::ProfileService>()
                                .map_err(io::Error::other)
                                .and_then(|native| profile.bind_service(native));
                            if let Err(error) = bound {
                                service.abort_startup(ReasonCode::RuntimeUnavailable).await;
                                return Err(error);
                            }
                            service.hot_profile = Some(profile);
                        }
                        Err(error) => {
                            service.abort_startup(ReasonCode::StorageUnavailable).await;
                            return Err(error);
                        }
                    }
                }
                // 只有成功提交启动 Profile 后才结束上一维护代次。
                let notice_dir = service.data_dir.clone();
                let notice_lease = service.instance_lock.clone();
                let maintenance = service.maintenance;
                service.maintenance_notice = match tokio::task::spawn_blocking(move || {
                    maintenance_notice::MaintenanceNotice::open(
                        &notice_dir,
                        maintenance,
                        notice_lease,
                    )
                })
                .await
                .map_err(io::Error::other)
                .and_then(|result| result)
                {
                    Ok(notice) => notice,
                    Err(error) => {
                        // 通知文件异常时仍允许查看恢复报告，维护确认接口按不可用处理。
                        tracing::warn!(kind = ?error.kind(), "maintenance notification ledger unavailable");
                        None
                    }
                };
                let operator_phase = match operator_maintenance::startup_state(
                    service
                        .state
                        .storage
                        .clone()
                        .filter(|_| !service.maintenance),
                    service.instance_lock.clone(),
                )
                .await
                {
                    Ok(state) => state,
                    Err(error) => {
                        service.abort_startup(ReasonCode::StorageUnavailable).await;
                        return Err(error);
                    }
                };
                let operator_paused = operator_phase.is_some_and(|state| {
                    state.phase != agent_storage_sqlite::OperatorMaintenancePhase::Ready
                });
                if !operator_paused
                    && let Some(settlement) = service.startup_settlement()
                    && let Err(error) = settlement.run().await
                {
                    tracing::warn!(%error, "startup effect reconciliation deferred");
                }
                let reason = if service.builtin_reattachment.is_some() {
                    ReasonCode::BuiltinPersistenceUnavailable
                } else if service.maintenance {
                    ReasonCode::RecoveryRequiresAttention
                } else if operator_paused {
                    ReasonCode::OperatorMaintenance
                } else {
                    ReasonCode::Ready
                };
                // 恢复事务已经提交，状态文件暂不可写时继续服务并保留可查询的状态。
                report_status(&service.status_file, reason);
                Ok(service)
            }
            Err(error) => {
                let _ = runtime.shutdown().await;
                report_status(&status_file, ReasonCode::RuntimeUnavailable);
                Err(error)
            }
        }
    }

    async fn verify_startup_recovery(
        &mut self,
        backup_directory: &Path,
        recovered: bool,
    ) -> io::Result<()> {
        let mut state = self.state.clone();
        let maintenance = self.maintenance;
        let instance_lock = self.instance_lock.clone();
        let backup_directory = backup_directory.to_path_buf();
        let backup_status = self.backup_status.clone();
        let (state, maintenance) = tokio::task::spawn_blocking(move || {
            let _guard = instance_lock;
            if recovered {
                return Ok((state, true));
            }
            let store = state.storage.as_ref().expect("startup mounted SQLite");
            if !maintenance {
                // 装配前再次校验现有数据。恢复事件和队首启动由最终事务发布。
                match store.validate_turn_queue() {
                    Ok(()) => return Ok((state, false)),
                    Err(StorageError::Recovery(_)) => {}
                    Err(error) => return Err(io::Error::other(error)),
                }
            }
            state.devices = None;
            backup_status.verify_previous(&backup_directory, || false);
            Ok((state, true))
        })
        .await
        .map_err(io::Error::other)??;
        self.state = state;
        self.maintenance = maintenance;
        Ok(())
    }

    pub fn local_addr(&self) -> io::Result<SocketAddr> {
        self.listener.local_addr()
    }

    /// 供进程内受信任启动器注册设备；公网接口不暴露此管理能力。
    pub fn device_credentials(&self) -> Option<crate::device_credentials::DeviceCredentials> {
        self.state.devices.clone()
    }

    /// 为本机 API 注入已安装插件清单。安装和启停仍由可信宿主执行。
    pub fn with_plugin_inventory(mut self, inventory: InstalledPluginInventory) -> Self {
        self.plugin_inventory = Some(inventory);
        self
    }

    /// 注入独立于业务数据库保管的检查点签名密钥。
    pub fn with_checkpoint_key(mut self, key: CheckpointSealKey) -> Self {
        self.checkpoint_key = Some(key);
        self
    }

    /// 只由托管启动器启用系统通知。手动启动和嵌入式服务仍可读取收件箱。
    pub fn with_desktop_notifications(mut self) -> Self {
        self.desktop_notifications = true;
        self
    }

    /// 托管进程向当前系统用户发布独立的短期维护凭据。
    pub fn with_managed_maintenance_credentials(mut self) -> Self {
        self.managed_maintenance_credentials = true;
        self
    }

    /// 可信托管启动器发布原生紧急撤销专用凭据，发布函数只接收当前监听地址及短期令牌。
    pub fn with_managed_plugin_emergency_credentials(
        mut self,
        publish: impl Fn(SocketAddr, &str, i64) -> io::Result<()> + Send + Sync + 'static,
    ) -> Self {
        self.managed_plugin_emergency_publisher = Some(Arc::new(publish));
        self
    }

    /// 初始凭据由可信启动器发布，后续续签由 Cordis 凭据插件托管。
    pub fn with_launcher_credential_renewal(
        mut self,
        publish: impl Fn() -> io::Result<()> + Send + Sync + 'static,
    ) -> Self {
        self.launcher_credential_renewals.push(Arc::new(publish));
        self
    }

    /// 停止接收新请求，结束长连接并等待已经接收的请求完成。
    pub async fn serve_until(
        self,
        stop: impl Future<Output = ()> + Send + 'static,
    ) -> io::Result<()> {
        self.require_no_wasi_routes()?;
        self.serve(stop, None).await
    }

    /// 运行本机服务及注入的模型。调度器从已持久化的执行槽取任务。
    pub async fn serve_with_model<P, G>(
        mut self,
        provider: P,
        gateway: G,
        stop: impl Future<Output = ()> + Send + 'static,
    ) -> io::Result<()>
    where
        P: KernelModelProvider + 'static,
        G: KernelTextGateway + 'static,
    {
        if self.maintenance {
            return self.serve(stop, None).await;
        }
        self.require_no_wasi_routes()?;
        let provider = match self
            .runtime
            .mount_service::<_, agent_plugins_model::ModelProviderService<P>>(
                agent_plugins_model::ModelProviderPlugin::new(),
                provider,
            )
            .await
        {
            Ok(service) => service.as_ref().clone(),
            Err(error) => {
                self.abort_startup(ReasonCode::RuntimeUnavailable).await;
                return Err(error);
            }
        };
        self.serve_with_model_inner(
            provider,
            agent_plugins_model::ModelProviderService::<P>::is_active,
            gateway,
            stop,
        )
        .await
    }

    async fn serve_with_model_inner<P, G>(
        mut self,
        provider: P,
        is_provider_active: fn(&P) -> bool,
        gateway: G,
        stop: impl Future<Output = ()> + Send + 'static,
    ) -> io::Result<()>
    where
        P: KernelModelProvider + Clone + 'static,
        G: KernelTextGateway + 'static,
    {
        if self.maintenance {
            return self.serve(stop, None).await;
        }
        let gateway = self.bind_tool_gateway(gateway).await?;
        let settings = crate::scheduler::SchedulerSettings::from(&self.runtime_profile);
        let checkpoint_key = self.checkpoint_key.take();
        let wasi_memory = self.wasi_memory.take();
        bind_static_provider_admission(&mut self.state, &provider, is_provider_active);
        self.serve(
            stop,
            Some(Box::new(move |state, signal| {
                Box::pin(async move {
                    let mut scheduler = crate::scheduler::TurnScheduler::new(provider, gateway)
                        .with_provider_readiness(is_provider_active);
                    if let Some(key) = checkpoint_key {
                        scheduler = scheduler.with_checkpoint_key(&key);
                    }
                    if let Some(ranker) = wasi_memory {
                        scheduler = scheduler.with_memory_ranker(ranker);
                    }
                    scheduler.run(state, settings, signal).await
                })
            })),
        )
        .await
    }

    fn serve(
        self,
        stop: impl Future<Output = ()> + Send + 'static,
        start_scheduler: Option<LaunchScheduler>,
    ) -> futures_util::future::BoxFuture<'static, io::Result<()>> {
        // 服务循环持有路由、运行插件和排空句柄。堆上保存该状态，避免各模型入口
        // 将大型 future 按值嵌入多层启动分支并耗尽 Windows 主线程栈。
        Box::pin(self.serve_inner(stop, start_scheduler))
    }

    fn snapshot_capture(&self) -> io::Result<Option<Arc<snapshot_worker::SnapshotCaptureService>>> {
        (!self.maintenance)
            .then(|| {
                self.runtime
                    .service::<snapshot_worker::SnapshotCaptureService>()
            })
            .transpose()
            .map_err(io::Error::other)
    }

    async fn serve_inner(
        mut self,
        stop: impl Future<Output = ()> + Send + 'static,
        start_scheduler: Option<LaunchScheduler>,
    ) -> io::Result<()> {
        let launcher_renewal_started = Instant::now();
        let edge = self
            .runtime
            .service::<edge_plugin::EdgeService>()
            .map_err(io::Error::other)?;
        let snapshots = self.snapshot_capture()?;
        let operator_store = self.state.storage.clone().filter(|_| !self.maintenance);
        let operator_state =
            operator_maintenance::startup_state(operator_store.clone(), self.instance_lock.clone())
                .await?;
        let paused_on_start = operator_state.is_some_and(|state| {
            state.phase != agent_storage_sqlite::OperatorMaintenancePhase::Ready
        });
        let deferred_settlement = if paused_on_start {
            self.startup_settlement()
        } else {
            None
        };
        let maintenance_dispatch =
            operator_state.map(|_| crate::scheduler::MaintenanceDispatch::new());
        // 监听前登记恢复停写，重启后的调度器从第一个循环起就能读到排空请求。
        let startup_drain = if paused_on_start {
            maintenance_dispatch
                .as_ref()
                .map(crate::scheduler::MaintenanceDispatch::begin_drain)
                .transpose()?
        } else {
            None
        };
        self.state.maintenance_dispatch = maintenance_dispatch.clone();
        let mut plugin_admins = plugin_admin_runtime::PluginAdminRegistry::default();
        let fixed_worker_health = self
            .installed_worker
            .as_ref()
            .map(worker_startup::InstalledWorkerRuntime::health_observation);
        if let Some(admin) = &self.plugin_admin {
            plugin_admins.register(admin.clone())?;
        }
        if let Some(wasi) = &self.wasi_online {
            for admin in wasi.admins() {
                plugin_admins.register(admin.clone())?;
            }
        }
        let (stop_primary, primary_signal) = watch::channel(false);
        let file_jobs = if operator_store.is_some() {
            Some(
                self.runtime
                    .mount_service::<_, FileMaintenanceService>(
                        FileMaintenancePlugin,
                        primary_signal.clone(),
                    )
                    .await?,
            )
        } else {
            None
        };
        let (shutdown, signal) = watch::channel(false);
        let stop_on_drop = shutdown::StopOnDrop(shutdown.clone());
        let (publish_notice, notices) =
            maintenance_notice::MaintenanceNotices::channel(self.maintenance_notice.take());
        let storage_watch = if !self.maintenance && self.state.storage.is_some() {
            Some(
                self.runtime
                    .mount_service::<_, runtime_maintenance::PrimaryWatchService>(
                        runtime_maintenance::PrimaryWatchPlugin,
                        runtime_maintenance::PrimaryWatchConfig {
                            data_dir: self.data_dir.clone(),
                            lease: self.instance_lock.clone(),
                            shutdown: signal.clone(),
                            stop_primary: stop_primary.clone(),
                            notices: publish_notice,
                        },
                    )
                    .await?,
            )
        } else {
            None
        };
        let desktop_delivery = if self.desktop_notifications {
            Some(
                self.runtime
                    .mount_service::<_, desktop_delivery::DesktopDeliveryService>(
                        desktop_delivery::DesktopDeliveryPlugin,
                        signal.clone(),
                    )
                    .await?,
            )
        } else {
            None
        };
        let credential_jobs = if self.state.model_credentials.is_some()
            || self.managed_maintenance_credentials
            || self.managed_plugin_emergency_publisher.is_some()
            || !self.launcher_credential_renewals.is_empty()
        {
            Some(
                self.runtime
                    .mount_service::<_, CredentialJobsService>(
                        CredentialJobsPlugin,
                        (primary_signal.clone(), signal.clone()),
                    )
                    .await?,
            )
        } else {
            None
        };
        let background = access::detached_writes::DetachedWrites::default();
        if paused_on_start {
            background.pause();
        }
        let published_profile = self.published_profile();
        let wasi_health = if let Some(wasi) = &self.wasi_online {
            Some(
                self.runtime
                    .mount_service::<_, plugin_supervision::WasiHealthService>(
                        plugin_supervision::WasiHealthPlugin,
                        plugin_supervision::WasiHealthConfig::new(
                            wasi.clone(),
                            published_profile,
                            primary_signal.clone(),
                            self.instance_lock.clone(),
                        ),
                    )
                    .await?,
            )
        } else {
            None
        };
        let worker_supervision = if self.installed_worker.is_some() || self.plugin_admin.is_some() {
            Some(
                self.runtime
                    .mount_service::<_, plugin_supervision::WorkerSupervisionService>(
                        plugin_supervision::WorkerSupervisionPlugin,
                        plugin_supervision::WorkerSupervisionConfig::new(
                            self.installed_worker.take(),
                            self.plugin_admin.clone(),
                            signal.clone(),
                            primary_signal.clone(),
                            background.clone(),
                            self.instance_lock.clone(),
                        ),
                    )
                    .await?,
            )
        } else {
            None
        };
        // 反向卸载时先排空调度器，再收回 Worker。实际派发仍待启动准备完成后开启。
        let scheduler = if !self.maintenance
            && let Some(launch) = start_scheduler
        {
            let budget = Duration::from_secs(
                self.runtime_profile
                    .maintenance_drain_timeout_seconds
                    .min(60),
            ) + Duration::from_secs(2);
            Some(
                self.runtime
                    .mount_service::<_, SchedulerService>(SchedulerPlugin, (launch, budget))
                    .await?,
            )
        } else {
            None
        };
        let health_check = manual_health::Context::for_service(
            &self,
            plugin_admins.clone(),
            fixed_worker_health.clone(),
        );
        let diagnostic_metrics = diagnostics::metrics::Metrics::new();
        let diagnostics = diagnostics::Context::for_service(
            &self,
            fixed_worker_health.clone(),
            plugin_admins.clone(),
            diagnostic_metrics.clone(),
        );
        let diagnostics_available = diagnostics.availability();
        let address = self.local_addr()?;
        let (listener, listener_lease) = if self.managed_plugin_emergency_publisher.is_some()
            || !self.launcher_credential_renewals.is_empty()
        {
            let socket = self.listener.into_std()?;
            let lease = Arc::new(socket.try_clone()?);
            (TcpListener::from_std(socket)?, Some(lease))
        } else {
            (self.listener, None)
        };
        let emergency_publisher = self
            .managed_plugin_emergency_publisher
            .zip(listener_lease.clone())
            .map(
                |(publish, lease)| -> Arc<scoped_operator_token::PublishOperatorToken> {
                    Arc::new(move |address, value, expiry| {
                        // 阻塞发布结束前，同一监听地址仍由原实例持有。
                        let _lease = &lease;
                        publish(address, value, expiry)
                    })
                },
            );
        let maintenance_credentials = self.managed_maintenance_credentials.then(|| {
            maintenance_credentials::MaintenanceCredentials::new(
                address,
                notices.clone(),
                self.instance_lock.clone(),
            )
        });
        let emergency_credentials = emergency_publisher.as_ref().map(|_| {
            scoped_operator_token::ScopedOperatorToken::new(address, self.instance_lock.clone())
        });
        let access = access::LocalAccess::new(
            address,
            self.state.clone(),
            self.bucket,
            self.maintenance,
            self.instance_lock.clone(),
            signal.clone(),
        )
        .with_maintenance_credentials(maintenance_credentials.clone())
        .with_emergency_credentials(emergency_credentials.clone());
        if paused_on_start {
            access.business_writes().pause();
        }
        let access_for_drain = access.clone();
        let manual_backup =
            manual_backup::ManualBackup::new(self.backup.clone(), self.instance_lock.clone());
        let session_exports = crate::session_export::SessionExports::new(self.data_dir.clone());
        let final_backup = self.backup.clone();
        self.backup_status.retention_days = self
            .backup
            .as_ref()
            .map(backup_scheduler::BackupScheduler::retention_days);
        let backup = self
            .backup
            .zip(file_jobs.as_ref())
            .map(|(scheduler, jobs)| {
                let backup_lock = self.instance_lock.clone();
                jobs.start(|signal| {
                    tokio::spawn(scheduler.run(signal, backup_lock, background.clone()))
                })
            })
            .transpose()?;
        let attachment_gc = self
            .state
            .storage
            .clone()
            .zip(file_jobs.as_ref())
            .map(|(store, jobs)| {
                let scheduler =
                    attachment_scheduler::AttachmentScheduler::new(store, self.data_dir.clone());
                let instance_lock = self.instance_lock.clone();
                let writes = background.clone();
                jobs.start(|signal| tokio::spawn(scheduler.run(signal, instance_lock, writes)))
            })
            .transpose()?;
        let maintenance_credential_task = maintenance_credentials
            .zip(credential_jobs.as_ref())
            .map(|(issuer, jobs)| jobs.start_maintenance(issuer, self.maintenance))
            .transpose()?;
        let interrupted = ShutdownSignal(signal.clone());
        let server_stop = shutdown.clone();
        let mut serving_stop = Box::pin(async move {
            tokio::select! {
                () = stop => {}
                () = wait_for_shutdown(Some(interrupted)) => {}
            }
            let _ = server_stop.send(true);
        });
        if let Some(scheduler) = &scheduler {
            scheduler.start(
                self.state.clone(),
                primary_signal.clone(),
                self.instance_lock.clone(),
            )?;
            if let Some(drained) = startup_drain {
                drained.await.map_err(io::Error::other)??;
            }
        }
        let operator_control = if operator_store.zip(snapshots.as_ref()).is_some() {
            let control = self
                .runtime
                .mount_service::<_, operator_maintenance::Control>(
                    operator_maintenance::ControlPlugin,
                    operator_maintenance::ControlConfig {
                        business: access.business_writes(),
                        background: background.clone(),
                        dispatch: maintenance_dispatch.filter(|_| scheduler.is_some()),
                        health: health_check.clone(),
                        data_dir: self.data_dir.clone(),
                        backup_status: self.backup_status.clone(),
                        startup_settlement: deferred_settlement,
                    },
                )
                .await?;
            Some(control.as_ref().clone())
        } else {
            None
        };
        let store = self.state.storage.clone();
        let snapshot_checks = snapshots
            .clone()
            .zip(file_jobs.as_ref())
            .map(|(snapshots, jobs)| {
                jobs.start(|signal| {
                    snapshot_worker::start(
                        snapshots,
                        self.snapshot_wake.clone(),
                        signal,
                        self.instance_lock.clone(),
                        background.clone(),
                    )
                })
            })
            .transpose()?;
        let desktop_task = desktop_delivery
            .map(|delivery| {
                let inbox = self
                    .state
                    .notification_inbox()
                    .filter(|_| !self.maintenance);
                let notices = notices.clone();
                let notice: crate::desktop_notifications::MaintenanceSource = Arc::new(move || {
                    notices
                        .current()
                        .map_or(Ok(None), |notice| notice.pending())
                });
                delivery.start(
                    self.data_dir.clone(),
                    inbox,
                    Some(notice),
                    self.instance_lock.clone(),
                )
            })
            .transpose()?;
        let audit_retention = store
            .clone()
            .zip(file_jobs.as_ref())
            .map(|(store, jobs)| {
                jobs.start(|signal| {
                    audit_retention::spawn(
                        store,
                        signal,
                        self.instance_lock.clone(),
                        background.clone(),
                    )
                })
            })
            .transpose()?;
        let model_credential_cleanup = self
            .state
            .model_credentials
            .clone()
            .zip(credential_jobs.as_ref())
            .map(|(credentials, jobs)| jobs.start_model_cleanup(credentials, background.clone()))
            .transpose()?;
        let model_credential_routes = model_credentials::routes(self.state.clone());
        let credential_revocation_routes = credential_revocation::routes(self.state.clone());
        let plugin_emergency_routes =
            plugin_emergency::routes(store.clone().filter(|_| !self.maintenance));
        let local_routes = axum::Router::new()
            .route(
                stop_control::PATH,
                axum::routing::post(stop_control::request)
                    .layer(axum::extract::DefaultBodyLimit::max(128)),
            )
            .route(
                manual_backup::PATH,
                axum::routing::post(manual_backup::create)
                    .layer(axum::extract::DefaultBodyLimit::max(2048)),
            )
            .route(
                "/api/v1/sessions/{session_id}/backup",
                axum::routing::get(backup_status::get_session_backup),
            )
            .with_state(self.state.clone());
        let reattachment_readiness = match &self.builtin_reattachment {
            Some(pending) => {
                critical_services::verify_reattachment_target(
                    &self.runtime,
                    &self.state,
                    pending.target(),
                )
                .await
            }
            None => Ok(()),
        };
        let mut app = router_with_transport(self.state, self.transport)
            .merge(local_routes)
            .merge(diagnostics::routes())
            .merge(manual_health::routes())
            .merge(operator_maintenance::routes())
            .merge(credential_revocation_routes)
            .merge(plugin_emergency_routes)
            .merge(ui::router())
            .merge(hot_profile::routes())
            .merge(model_credential_routes)
            .layer(Extension(self.runtime.health_observer()))
            .layer(Extension(
                crate::observability::event_connections::EventBacklog::default(),
            ))
            .layer(Extension(health_check))
            .layer(Extension(ShutdownSignal(signal.clone())))
            .layer(Extension(crate::session_deletion::ManagedData(
                self.data_dir.clone(),
            )))
            .layer(Extension(stop_control::StopControl(shutdown.clone())))
            .layer(Extension(self.deletion_fence))
            .layer(Extension(manual_backup))
            .layer(Extension(session_exports))
            .layer(Extension(diagnostics))
            .layer(middleware::from_fn_with_state(access, access::check))
            .layer(middleware::from_fn_with_state(
                diagnostic_metrics,
                diagnostics::metrics::observe,
            ))
            .layer(middleware::from_fn(crate::observability::observe_request));
        if let Some(operator_control) = operator_control {
            app = app.layer(Extension(operator_control));
        }
        if let Some(inventory) = self.plugin_inventory {
            app = app.layer(Extension(inventory));
        }
        if let Some(available) = diagnostics_available {
            app = app.layer(Extension(available));
        }
        if let Some(profile) = self.hot_profile {
            app = app.layer(Extension(profile));
        }
        app = app.layer(Extension(notices));
        if self.desktop_notifications {
            app = app.layer(Extension(crate::DesktopDeliveryDirectory(
                self.data_dir.clone(),
            )));
        }
        if !plugin_admins.is_empty() {
            app = app.layer(Extension(plugin_admins));
        }
        if let Some(health) = fixed_worker_health {
            app = app.layer(Extension(health));
        }
        if let Some(wasi) = self.wasi_online {
            app = app.layer(Extension(wasi));
        }
        // 监听端口已绑定，恢复路由也已装配。此时记录只读维护可用的耗时。
        self.backup_status.last_recovery = backup_timing::observe(
            &self.data_dir,
            self.verified_backup_recovery_started,
            self.instance_lock.clone(),
        )
        .await;
        let reattachment = if let Some(pending) = self.builtin_reattachment.take() {
            let result = match reattachment_readiness {
                Ok(()) => {
                    builtin_reattachment::finish_startup(
                        pending,
                        store.clone(),
                        self.data_dir.clone(),
                        self.backup_status.clone(),
                        self.instance_lock.clone(),
                        &mut serving_stop,
                    )
                    .await
                }
                Err(error) => Err(error),
            };
            if matches!(&result, Ok(true)) {
                report_status(&self.status_file, ReasonCode::OperatorMaintenance);
            }
            result
        } else {
            Ok(true)
        };
        let reattachment_incomplete = !matches!(&reattachment, Ok(true));
        app = app.layer(Extension(self.backup_status));
        let mut launcher_credential_tasks = Vec::new();
        let served = if reattachment_incomplete {
            // 恢复失败或取消时，已经发布的初始凭据不再续签。
            reattachment.map(|_| ())
        } else {
            if let Some((jobs, lease)) = credential_jobs.as_ref().zip(listener_lease) {
                let initial_delay = credential_jobs::LAUNCHER_RENEWAL_INTERVAL
                    .saturating_sub(launcher_renewal_started.elapsed());
                for publish in self.launcher_credential_renewals {
                    launcher_credential_tasks.push(jobs.start_launcher_renewal(
                        publish,
                        lease.clone(),
                        initial_delay,
                    )?);
                }
            }
            let emergency_credential_task = emergency_credentials
                .zip(emergency_publisher)
                .zip(credential_jobs.as_ref())
                .map(|((issuer, publish), jobs)| jobs.start_emergency(issuer, publish))
                .transpose()?;
            edge.serve(listener, app, async move {
                serving_stop.await;
                // 等待已进入系统凭据库的发布。监听还未释放，旧实例不能覆盖新实例的地址凭据。
                if let Some(publisher) = emergency_credential_task
                    && publisher.await.is_err()
                {
                    tracing::warn!("plugin emergency credential publisher interrupted");
                }
            })
            .await
        };
        let _ = shutdown.send(true);
        stop_primary.send_replace(true);
        for result in futures_util::future::join_all(launcher_credential_tasks).await {
            if result.is_err() {
                tracing::warn!(target: "codeagent_observability", "launcher credential publisher interrupted");
            }
        }
        if let Some(health) = wasi_health {
            health.stop_and_join().await;
        }
        if let Some(watcher) = storage_watch {
            watcher.wait_for_exit().await;
        }
        if let Some(task) = maintenance_credential_task
            && task.await.is_err()
        {
            tracing::warn!("maintenance credential publisher interrupted");
        }
        access_for_drain.drain_detached_writes().await;
        if let Some(task) = model_credential_cleanup
            && task.await.is_err()
        {
            tracing::warn!("model credential retirement task interrupted");
        }
        // 通知投递失败不影响主库和运行时的正常关闭。
        if let Some(task) = desktop_task
            && let Err(error) = task.await
        {
            tracing::warn!(target: "codeagent_observability", %error, "desktop notification task failed");
        }
        let backup_done = match backup {
            Some(task) => task.await.map_err(io::Error::other),
            None => Ok(()),
        };
        let scheduler_done = match scheduler {
            Some(scheduler) => scheduler.drain().await,
            None => Ok(()),
        };
        let scheduler_drained = !matches!(&scheduler_done, Err(DrainError::TimedOut));
        let scheduler_done = scheduler_done.map_err(io::Error::from);
        let artifact_done = self
            .artifact_gateway
            .close_and_drain(Duration::from_secs(1))
            .await;
        // 先排空 Turn，再停 Worker。停机状态发布和锁释放都在 Worker 退出之后。
        let worker_done = match worker_supervision {
            Some(workers) => workers.stop_and_join().await,
            None => Ok(()),
        };
        let attachment_gc_done = match attachment_gc {
            Some(task) => task.await.map_err(io::Error::other),
            None => Ok(()),
        };
        let audit_retention_done = match audit_retention {
            Some(task) => task.await.map_err(io::Error::other),
            None => Ok(()),
        };
        let snapshot_checks_done = match snapshot_checks {
            Some(task) => task.await.map_err(io::Error::other),
            None => Ok(()),
        };
        let snapshotted = if let Some((store, snapshots)) = store
            .filter(|store| {
                !reattachment_incomplete
                    && store.runtime_fault().is_none()
                    && scheduler_drained
                    && artifact_done.is_ok()
            })
            .zip(snapshots)
        {
            let snapshot_lock = self.instance_lock.clone();
            tokio::task::spawn_blocking(move || {
                let _guard = snapshot_lock;
                let snapshots = shutdown::capture_snapshots(
                    &store,
                    snapshots.as_ref(),
                    "shutdown",
                    agent_contracts::SnapshotTrigger::Shutdown,
                );
                // 日常采集和写请求已经退出，最后一次归档包含停机快照产生的 WAL。
                let wal = final_backup.map_or(Ok(()), |scheduler| scheduler.finish_wal_capture());
                if let Err(error) = &wal {
                    tracing::warn!(kind = ?error.kind(), "final WAL capture failed");
                }
                snapshots.and(wal)
            })
            .await
            .map_err(io::Error::other)
            .and_then(|result| result)
        } else {
            Ok(())
        };
        let disposed = self.runtime.shutdown().await.map_err(io::Error::other);
        let result = served
            .and(backup_done)
            .and(scheduler_done)
            .and(artifact_done)
            .and(worker_done)
            .and(attachment_gc_done)
            .and(audit_retention_done)
            .and(snapshot_checks_done)
            .and(snapshotted)
            .and(disposed);
        let reason = if reattachment_incomplete {
            ReasonCode::BuiltinPersistenceUnavailable
        } else if result.is_ok() {
            ReasonCode::Stopped
        } else {
            ReasonCode::ShutdownFailed
        };
        let published = self.status_file.publish(reason).map(|_| ());
        // 已接收请求、最终快照和状态发布完成后，下一实例才可取得锁。
        drop(self.instance_lock);
        drop(stop_on_drop);
        result.and(published)
    }
}

fn recover_attachment_gc(store: &SqliteStore) {
    // 主库恢复通过后，在实例锁内将上次中断的附件回收交还队列。
    match store.recover_attachment_gc_claims() {
        Ok(report) if report.inconsistent != 0 => tracing::warn!(
            count = report.inconsistent,
            "attachment GC claims require maintenance"
        ),
        Err(error) => tracing::warn!(%error, "could not recover attachment GC queue"),
        _ => {}
    }
}

fn report_status(status: &StatusFile, reason: ReasonCode) {
    if let Err(error) = status.publish(reason) {
        tracing::warn!(%error, "could not publish service status");
    }
}

pub(crate) fn lock_data_dir(data_dir: &Path) -> io::Result<File> {
    let mut directory = fs::DirBuilder::new();
    directory.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        directory.mode(0o700);
    }
    directory.create(data_dir)?;
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(data_dir.join("service.lock"))?;
    // 进程退出时操作系统释放实例锁，锁文件可以留作下一次启动使用。
    file.try_lock().map_err(io::Error::from)?;
    Ok(file)
}
