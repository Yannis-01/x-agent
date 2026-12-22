//! 本机用户服务的实例资源和公共入口。
//!
//! 启动模块负责验证环境和装配依赖，服务模块负责接纳请求和排空。
//! 监听地址与实例锁由 LocalService 持有，后台工作按需要共享对应的租约。

use self::builtin_runtime::BuiltinRuntime;
use crate::mock_runtime::agent_loop::CheckpointSealKey;
use crate::{InstalledPluginInventory, ServerState};
use agent_runtime_contracts::services::AgentRuntimeService;
use codeagent_plugin_configuration_and_feature_flags::{Runtime, Transport};
use codeagent_plugin_session_management::storage::{SessionDeletionFence, SqliteStore};
use configuration_and_feature_flags_contracts::services::feature_flags::FeatureFlagSdk;
use context_management_contracts::session::service::SessionService;
use identity_and_credentials_contracts::services::AuthenticatedUserProfilePublisher;
use std::{fs::File, io, net::SocketAddr, path::PathBuf, sync::Arc, time::Instant};

mod access;
#[cfg(test)]
mod agent_kernel_tests;
mod assemble_runtime;
pub use assemble_runtime::{AssemblyRequest, LocalServiceProfile, ServingMode, shutdown_outcome};
pub use core_bootstrap_plan::{AssemblyContext, AssemblyPlanError, HostMount, HostMountEntry};
pub use core_runtime_services::shutdown::{ShutdownError, ShutdownReason};
mod attachment_scheduler;
mod audit_retention;
pub(crate) use core_bootstrap_backup::backup_catalog;
pub(crate) use core_bootstrap_backup::backup_recovery;

pub fn migration_recovery_image(
    data_dir: &std::path::Path,
) -> std::io::Result<Option<std::path::PathBuf>> {
    let backups = data_dir.join("backups");
    Ok(backup_recovery::pending_backup(&backups)?.map(|name| backups.join(name)))
}
mod backup_scheduler;
mod builtin_persistence;
mod builtin_reattachment;
pub(crate) mod builtin_runtime;
pub(crate) mod process_events;
mod public_events;
pub use builtin_persistence::{
    BuiltinPersistenceAction, BuiltinPersistencePhase, BuiltinPersistencePreview,
    BuiltinPersistenceStatus, BuiltinPluginStatus, BuiltinPluginTarget,
    builtin_persistence_receipt, builtin_persistence_status, builtin_plugin_receipt,
    builtin_plugin_status, confirm_builtin_persistence, confirm_builtin_plugin,
    preview_builtin_persistence, preview_builtin_plugin,
};
pub(crate) mod backup_status;
mod backup_timing;
mod credential_jobs;
mod credential_revocation;
pub(crate) mod critical_kernel;
pub(crate) mod critical_policy;
mod critical_services;
mod desktop_delivery;
mod diagnostics;
mod edge_plugin;
pub(crate) mod event_scopes;

pub(crate) mod execution_recovery;
mod file_maintenance;
mod hook_host;
mod host_assembly;
mod hot_profile;
pub(crate) mod maintenance_credentials;
pub(crate) mod maintenance_notice;
mod manual_backup;
pub(crate) mod manual_health;
pub(crate) mod model_credentials;
mod online_provider;
pub(crate) mod operator_maintenance;
pub mod platform_login;
mod plugin_admin_recovery;
mod plugin_emergency;
mod plugin_state_init;
pub(crate) mod releases;
#[cfg(test)]
#[path = "../tests/unit/service/session_fixture.rs"]
mod session_fixture;
pub(crate) use core_bootstrap_recovery::workspace_requirements;
pub use plugin_state_init::initialize_local_worker_state;
pub(crate) mod plugin_admin_runtime;
mod plugin_supervision;
mod rate_limit;
mod runtime_maintenance;
mod runtime_plugins;
pub use core_bootstrap_agent_kernel::AgentKernelStartup;
/// 内核装配需要的宿主能力。`KernelHost` 定义在 agent-kernel crate，
/// `BuiltinRuntime` 定义在插件框架 crate，两个类型都不属于本 crate，因此按孤儿
/// 规则用本地包装实现该 trait，而不直接为 `BuiltinRuntime` 写 impl。
pub(crate) struct KernelRuntimeHost<'a>(&'a mut BuiltinRuntime);

impl core_bootstrap_agent_kernel::KernelHost for KernelRuntimeHost<'_> {
    async fn mount<P: cordis_rs::Plugin>(
        &mut self,
        id: core_contracts::PluginId,
        plugin: P,
        config: P::Config,
    ) -> io::Result<cordis_rs::FiberState> {
        self.0.mount(id, plugin, config).await
    }

    async fn mount_service<P: cordis_rs::Plugin, S: cordis_rs::Service>(
        &mut self,
        plugin: P,
        config: P::Config,
    ) -> io::Result<Arc<S>> {
        self.0.mount_service(plugin, config).await
    }

    fn service<S: cordis_rs::Service>(&self) -> io::Result<Arc<S>> {
        self.0.service::<S>().map_err(io::Error::other)
    }

    async fn settled_state(
        &self,
        id: &core_contracts::PluginId,
    ) -> io::Result<Option<cordis_rs::FiberState>> {
        self.0.settled_state(id).await
    }

    async fn unmount(&mut self, id: &core_contracts::PluginId) -> io::Result<bool> {
        self.0.unmount(id).await
    }
}
pub(crate) use runtime_plugins::ToolRuntimeHandle;
mod scoped_operator_token;
mod session_recovery;
pub use session_recovery::confirm_local_session_recovery;
mod scheduler_plugin;
pub(crate) mod sdk_ready;
mod serving;
#[cfg(test)]
pub(crate) use serving::SETTINGS_MODEL_CONNECTIONS;
pub(crate) mod settings_model_credentials;
mod shutdown;
mod snapshot_worker;
mod startup;
pub use host_assembly::HostAssembly;
pub use startup::FeatureFlagStartup;
pub use startup::FeatureFlagStartupFactory;
pub use startup::mount_sse_event_bus;
pub(crate) mod host_activity;
pub(crate) mod live_progress;
mod loopback;
mod media_content;
mod startup_resources;
mod status_file;
pub(crate) mod stop_control;
pub(crate) mod worker_health;
mod worker_startup;
pub use worker_startup::{InstalledWorkerRuntime, WorkerBinding};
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

fn resolve_file_system(state: &ServerState) -> Option<fs_contracts::services::FileSystemService> {
    state
        .lifecycle_context()
        .and_then(|context| {
            context
                .get::<fs_contracts::services::FileSystemService>()
                .ok()
        })
        .and_then(|service| service.call(|service, _| service.clone()).ok())
}

fn resolve_storage_service(
    state: &ServerState,
) -> Option<std::sync::Arc<storage_contracts::services::StorageService>> {
    let context = state.lifecycle_context()?;
    let reference = context
        .get::<storage_contracts::services::StorageService>()
        .ok()?;
    Some(reference.trace(context).original().clone())
}

fn resolve_context_attachments(
    state: &ServerState,
) -> Option<Arc<context_management_contracts::context::service::ContextAttachmentsService>> {
    let context = state.lifecycle_context()?;
    let reference = context
        .get::<context_management_contracts::context::service::ContextAttachmentsService>()
        .ok()?;
    Some(reference.trace(context).original().clone())
}

fn resolve_artifact_gateway(state: &ServerState) -> Option<crate::ArtifactGateway> {
    let context = state.lifecycle_context()?;
    let reference = context.get::<crate::ArtifactGateway>().ok()?;
    let service = reference.trace(context).original().clone();
    Some(service.as_ref().clone())
}

fn resolve_manual_model_probe(
    state: &ServerState,
) -> Option<codeagent_plugin_model_providers::LoopbackModelProbe> {
    let context = state.lifecycle_context()?;
    let reference = context
        .get::<codeagent_plugin_model_providers::LoopbackModelService>()
        .ok()?;
    let service = reference.trace(context).original().clone();
    Some(service.probe_handle())
}

/// 持有监听端口和数据目录的实例锁。先恢复已提交状态，再处理请求。
pub struct LocalService {
    // 路由、恢复和调度共享同一份状态；监听套接字在启动失败时随实例一起释放。
    state: ServerState,
    snapshot_wake: Arc<tokio::sync::Notify>,
    data_dir: PathBuf,
    http: Arc<core_runtime_services::http_server::HttpServerService>,
    // 外部持久化任务可克隆此租约，避免服务 Future 结束后与下一实例并发写入。
    instance_lock: Arc<File>,
    platform_login: Option<platform_login::PlatformLoginMount>,
    runtime: BuiltinRuntime,
    runtime_mounts: runtime_plugins::RuntimeMounts,
    readiness: StartupReadiness,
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
    release_query: Option<codeagent_plugin_updates_and_operations::ReleaseQueryConfig>,
    authenticated_user_profile: Option<Arc<AuthenticatedUserProfilePublisher>>,
    pre_ready_status: Option<ServiceStatus>,
    startup_reason: ReasonCode,
    startup_profile_publication:
        Option<codeagent_plugin_configuration_and_feature_flags::PublishedProfile>,
    plugin_inventory: Option<InstalledPluginInventory>,
    installed_worker: Option<InstalledWorkerRuntime>,
    plugin_admin: Option<plugin_admin_runtime::PluginAdminRuntime>,
    wasi_online: Option<wasi_online::WasiOnline>,
    checkpoint_key: Option<CheckpointSealKey>,
    deletion_fence: SessionDeletionFence,
}

pub use core_runtime_services::http_server::RegisteredRoute;

type RouteInventorySender = tokio::sync::oneshot::Sender<io::Result<Vec<RegisteredRoute>>>;

#[derive(Default)]
struct StartupReadiness {
    sdk: Option<sdk_ready::ReadyOutput>,
    assembly: Option<tokio::sync::oneshot::Sender<()>>,
    routes: Option<RouteInventorySender>,
}

type PersistenceService = SqliteStore;

impl LocalService {
    /// Sample active plugin HTTP registrations at listener readiness.
    /// The receiver closes if startup exits before reaching that point.
    /// Host router literals and inactive 503 declarations are outside this inventory.
    pub fn observe_route_inventory(
        &mut self,
    ) -> tokio::sync::oneshot::Receiver<io::Result<Vec<RegisteredRoute>>> {
        let (send, receive) = tokio::sync::oneshot::channel();
        self.readiness.routes = Some(send);
        receive
    }

    pub fn boot_id(&self) -> &str {
        &self.state.host.boot_id
    }

    pub fn bind_handoff(&mut self, path: PathBuf) {
        self.state.host.handoff = Some(path);
    }

    pub fn bind_resident_sdk_device(
        &mut self,
        device_id: String,
        logout: impl Fn(&str) -> io::Result<()> + Send + Sync + 'static,
    ) {
        self.state.host.resident = Some(host_activity::ResidentDevice {
            device_id: Arc::from(device_id),
            logout: Arc::new(logout),
        });
    }

    pub fn with_release_query(
        mut self,
        config: codeagent_plugin_updates_and_operations::ReleaseQueryConfig,
    ) -> Self {
        self.release_query = Some(config);
        self
    }

    /// Share the trusted authentication provider's in-memory profile with release queries.
    pub fn with_authenticated_user_profile(
        mut self,
        profile: Arc<AuthenticatedUserProfilePublisher>,
    ) -> Self {
        self.authenticated_user_profile = Some(profile);
        self
    }

    /// Trusted host control for native modules. This does not expose a client installation API.
    pub fn native_plugin_loader(&self) -> io::Result<cordis_loader::PluginLoader> {
        self.runtime
            .context()
            .get::<cordis_loader::PluginLoader>()
            .map_err(io::Error::other)?
            .call(|loader, _| loader.clone())
            .map_err(io::Error::other)
    }

    /// Obtain the filesystem service for trusted, already authorized callers.
    pub fn file_system(&self) -> Option<fs_contracts::services::FileSystemService> {
        resolve_file_system(&self.state)
    }

    /// Obtain the storage service for trusted, already authorized callers.
    pub fn storage(&self) -> Option<std::sync::Arc<storage_contracts::services::StorageService>> {
        resolve_storage_service(&self.state)
    }

    /// 已装配的工具运行时；可信调用方可在运行中的服务里注册工具和策略。
    pub fn tool_runtime(&self) -> Option<Arc<crate::service::ToolRuntimeHandle>> {
        self.state.tool_runtime.clone()
    }

    /// 已装配的上下文附件服务。可用技能与命令的清单登记为它的一个静态
    /// 附件段（`available_extensions`），随每次请求提供给模型；可信调用方
    /// 和联调测试通过这个句柄读取它。
    pub fn context_attachments(
        &self,
    ) -> Option<Arc<context_management_contracts::context::service::ContextAttachmentsService>>
    {
        resolve_context_attachments(&self.state)
    }

    /// 为已授权的宿主调用方提供模型推理句柄。
    /// `context` 携带主体、会话、截止时间及取消令牌。传入的 `routes` 须与调用主体和工作区
    /// 一致，用于确定模型可见范围。作用域无效、上下文带有 Turn 标识或模型目录不可用时
    /// 返回 `None`。已接纳的 Turn 由调度器用经过核验的接入绑定装配同一推理接口。
    pub fn model_inference<'a>(
        &'a self,
        context: core_contracts::CallContext,
        routes: Option<&'a core_contracts::ModelRouteScope>,
    ) -> Option<impl model_access_contracts::inference::LlmRuntimeApi + 'a> {
        let workspace = context
            .workspace_id
            .as_ref()
            .map(core_contracts::WorkspaceId::as_str);
        if context.turn_id.is_some()
            || routes.map_or(workspace.is_some(), |scope| {
                scope.owner_id != context.subject_id.as_str()
                    || scope.workspace_id.as_deref() != workspace
            })
        {
            return None;
        }
        let services = self.runtime.context();
        let defaults = services
            .get::<model_providers_contracts::model_defaults::ModelCallDefaults>()
            .ok();
        Some(
            crate::model_inference::catalog_runtime(
                self.state.model_catalog()?,
                self.state.model_selector(),
                routes,
                context,
            )
            .with_call_defaults(defaults)
            .with_request_log(services.get().ok()),
        )
    }

    pub(super) fn published_profile(
        &self,
    ) -> Option<codeagent_plugin_configuration_and_feature_flags::PublishedProfile> {
        self.hot_profile
            .as_ref()
            .map(hot_profile::HotProfile::publication)
            .or_else(|| self.startup_profile_publication.clone())
    }

    /// 获取在服务发布就绪前装配的写入入口。维护模式保留默认拒绝网关。
    pub fn artifact_gateway(&self) -> crate::ArtifactGateway {
        resolve_artifact_gateway(&self.state).unwrap_or_default()
    }

    /// 获取当前 Cordis 代次发布的对话 Runtime；业务入口由 `AgentRuntimeApi` 提供。
    pub fn agent_runtime(&self) -> io::Result<Arc<AgentRuntimeService>> {
        self.runtime.service().map_err(io::Error::other)
    }

    /// 返回可信宿主装配插件所用的当前 Cordis 上下文。
    pub fn cordis_context(&self) -> cordis_rs::Context {
        self.runtime.context()
    }

    pub fn session_service(&self) -> io::Result<cordis_rs::ServiceRef<SessionService>> {
        self.runtime
            .context()
            .get::<SessionService>()
            .map_err(io::Error::other)
    }

    /// Mount a trusted plugin whose service dependencies are declared through Cordis.
    pub async fn mount_plugin<P: cordis_rs::Plugin>(
        &mut self,
        id: core_contracts::PluginId,
        plugin: P,
        config: P::Config,
    ) -> io::Result<Arc<cordis_rs::FiberHandle>> {
        self.runtime.mount_handle(id, plugin, config).await
    }

    /// Mounts a trusted in-process HTTP plugin before serving.
    /// The returned fiber can be restarted or disposed while serving.
    pub async fn mount_http_plugin<P: cordis_rs::Plugin>(
        &mut self,
        id: core_contracts::PluginId,
        plugin: P,
        config: impl FnOnce(agent_plugin_http::HttpRegistrar) -> P::Config,
    ) -> io::Result<Arc<cordis_rs::FiberHandle>> {
        let (registrar, mount) = self.http.0.registrar()?;
        let fiber = self.mount_plugin(id, plugin, config(registrar)).await?;
        mount.bind(&fiber);
        Ok(fiber)
    }

    pub fn enable_sdk_ready(&mut self, output: sdk_ready::ReadyOutput) {
        self.readiness.sdk = Some(output);
    }

    pub fn in_maintenance(&self) -> bool {
        self.maintenance
    }

    pub fn local_addr(&self) -> io::Result<SocketAddr> {
        self.http.0.local_addr()
    }

    /// 供进程内受信任启动器注册设备；公网接口不暴露此管理能力。
    pub fn device_credentials(&self) -> Option<crate::device_credentials::DeviceCredentials> {
        self.state.devices.clone()
    }

    /// Internal feature decisions for trusted callers hosted with this Core instance.
    pub fn feature_flags(&self) -> Option<Arc<FeatureFlagSdk>> {
        self.runtime.service().ok()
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

    /// 只读维护模式保留查询能力，写入方必须使用已挂载的快照 Service。
    fn snapshot_capture(&self) -> io::Result<Option<Arc<snapshot_worker::SnapshotCaptureService>>> {
        (!self.maintenance)
            .then(|| {
                self.runtime
                    .service::<snapshot_worker::SnapshotCaptureService>()
            })
            .transpose()
            .map_err(io::Error::other)
    }
}

/// Only classify the I/O kind: the wrapped error can contain paths or credentials.
pub(crate) fn io_error_type(error: &io::Error) -> &'static str {
    use io::ErrorKind;
    match error.kind() {
        ErrorKind::NotFound => "not_found",
        ErrorKind::PermissionDenied => "permission_denied",
        ErrorKind::AlreadyExists => "already_exists",
        ErrorKind::NotADirectory => "not_a_directory",
        ErrorKind::IsADirectory => "is_a_directory",
        ErrorKind::ReadOnlyFilesystem => "read_only_filesystem",
        ErrorKind::StorageFull => "storage_full",
        ErrorKind::InvalidInput => "invalid_input",
        ErrorKind::InvalidData => "invalid_data",
        ErrorKind::TimedOut => "timed_out",
        ErrorKind::Interrupted => "interrupted",
        ErrorKind::WouldBlock => "would_block",
        ErrorKind::UnexpectedEof => "unexpected_eof",
        ErrorKind::WriteZero => "write_zero",
        _ => "io",
    }
}

fn task_error_type(error: &tokio::task::JoinError) -> &'static str {
    if error.is_panic() {
        "panic"
    } else {
        "cancelled"
    }
}

fn recover_attachment_gc(store: &SqliteStore) {
    // 主库恢复通过后，在实例锁内将上次中断的附件回收交还队列。
    match store.recover_attachment_gc_claims() {
        Ok(report) if report.inconsistent != 0 => tracing::warn!(
            count = report.inconsistent,
            "attachment GC claims require maintenance"
        ),
        Err(error) => {
            tracing::warn!(
                { "error.type" = crate::persistence::storage_error_type(&error) },
                "could not recover attachment GC queue"
            )
        }
        _ => {}
    }
}

fn report_status(status: &StatusFile, reason: ReasonCode) {
    if let Err(error) = status.publish(reason) {
        tracing::warn!(
            ?reason,
            "error.type" = io_error_type(&error),
            "could not publish service status"
        );
    }
}

pub use core_bootstrap_recovery::paths::{create_data_dir, lock_data_dir};
