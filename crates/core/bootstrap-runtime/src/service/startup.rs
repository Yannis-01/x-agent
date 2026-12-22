//! 处理本机服务启动和恢复。准备完成后才允许接纳请求。

mod session_profiles;
use super::public_events::{PublicEventAdapters, PublicEventAdaptersPlugin};
use super::{
    HostMountEntry, LocalService, PersistenceService, ReasonCode, StatusFile, backup_scheduler,
    backup_status,
    builtin_runtime::BuiltinRuntime,
    critical_services, edge_plugin,
    host_assembly::{
        HostAssembly, HostAssemblyParts, PendingReplacement, PendingReplacements, run_host_mount,
    },
    hot_profile, lock_data_dir, maintenance_notice, operator_maintenance,
    platform_login::{PlatformLoginExtension, mount_platform_login, take_extension},
    plugin_admin_recovery, rate_limit, report_status, runtime_plugins,
};
use crate::{
    ServerState,
    observability::{
        storage_metrics::{
            StorageTelemetryPlugin, StorageTelemetryService, WriteTelemetrySink,
            default_write_telemetry,
        },
        tool_metrics::{
            ToolTelemetryPlugin, ToolTelemetryService, ToolTelemetrySink, default_tool_telemetry,
        },
    },
};
use axum::handler::Handler;
use codeagent_plugin_configuration_and_feature_flags::{Profile, SettingsPlugin, StartupSettings};
use codeagent_plugin_extension_management::TrustedKeyRing;
use codeagent_plugin_hook_management::{CodeAgentHooksConfig, CodeAgentHooksPlugin};
use codeagent_plugin_observability_service::CurrentValuesPlugin;
use codeagent_plugin_sdk_integration::plugin::browser::{
    BrowserRoutesConfig, BrowserRoutesPlugin, BrowserStreamHandler,
};
use codeagent_plugin_sdk_integration::plugin::sdk_http_adapter::{
    SdkHttpAdapterPlugin, conversions,
};
use codeagent_plugin_sdk_integration::sse_event_bus::SseEventBusService;
use codeagent_plugin_sdk_integration::sse_event_bus::{
    EventBusOptions, SseEventBusConfig, SseEventBusPlugin,
};
use codeagent_plugin_session_management::storage::StorageError;
use configuration_and_feature_flags_contracts::{
    config::PlatformLoginMode,
    services::{SettingsProvider, feature_flags::FeatureFlagProvider},
};
use cordis_rs::{FiberState, Service};
use core_bootstrap_plan::assembly_plan;
use core_contracts::PluginId;
use hook_management_contracts::services::CodeAgentHooksService;
use observability_service_contracts::services::CurrentValueRegistrationService;
use std::{
    io,
    net::SocketAddr,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

mod storage;
use storage::StartupStorage;

#[derive(Default)]
/// Feature-flag configuration supplied by a trusted product entry point.
pub struct FeatureFlagStartup {
    /// In-process provider. The default uses only Core's overrides and defaults.
    pub provider: Option<Arc<dyn FeatureFlagProvider>>,
    /// Explicit polling interval. Zero disables periodic polling.
    pub refresh_interval: Option<Duration>,
}

pub type FeatureFlagStartupFactory = Box<dyn FnOnce() -> FeatureFlagStartup + Send>;

/// 可信启动器提供的扩展配置，YAML Profile 只配置已由代码接受的能力。
///
/// 这是 bootstrap 内部的启动参数集合；产品宿主使用公开的 [`HostAssembly`]。
pub(crate) struct TrustedStartupPlugins {
    pub(super) settings: StartupSettings,
    pub(super) flag_settings_path: Option<PathBuf>,
    pub(super) mcp_startup: codeagent_plugin_mcp::McpStartup,
    /// Shared ACP transcript root when window-specific runtime databases are in use.
    pub(super) session_root: Option<std::path::PathBuf>,
    /// 可信启动器的插件包信任根，生命周期跟随本次 Cordis 挂载。
    pub(super) package_trust: Option<TrustedKeyRing>,
    pub(super) feature_flags: Option<FeatureFlagStartupFactory>,
    pub(super) policy_rules: Vec<codeagent_plugin_security_checks::PolicyRule>,
    pub(super) write_telemetry: Option<WriteTelemetrySink>,
    pub(super) tool_telemetry: Option<ToolTelemetrySink>,
    /// 可信宿主提供的声明式 Hooks 配置。存在时在 Core 启动阶段挂载。
    pub(super) declarative_hooks: Option<CodeAgentHooksConfig>,
    /// 本次进程的启动方式，在任何业务插件挂载之前发布；只有一次性的 CLI 运行是非交互式。
    pub(super) launch: core_runtime_services::LaunchMode,
    /// AgentKernel 并行装配开关（默认关闭）。开启后内核代次并行 active，不切流。
    pub(super) agent_kernel: super::AgentKernelStartup,
    pub(super) mounts: Vec<HostMountEntry>,
    /// 本进程显式选择的 inspector 端口；`None` 表示不启动 inspector。
    pub(super) inspector_port: Option<u16>,
}

impl Default for TrustedStartupPlugins {
    fn default() -> Self {
        Self {
            settings: StartupSettings::default(),
            flag_settings_path: None,
            mcp_startup: Default::default(),
            session_root: None,
            package_trust: None,
            feature_flags: None,
            policy_rules: Vec::new(),
            write_telemetry: None,
            tool_telemetry: None,
            // 默认生产装配挂载声明式 Hooks：宿主能力由 Core 自己提供，注册项全部来自 settings。
            declarative_hooks: Some(CodeAgentHooksConfig::native(
                Arc::new(super::hook_host::CoreHookHost::new()),
                Vec::new(),
            )),
            launch: core_runtime_services::LaunchMode::Interactive,
            agent_kernel: super::AgentKernelStartup::default(),
            mounts: Vec::new(),
            inspector_port: None,
        }
    }
}

impl From<HostAssembly> for TrustedStartupPlugins {
    fn from(assembly: HostAssembly) -> Self {
        let HostAssemblyParts {
            settings,
            flag_settings_path,
            mcp_startup,
            session_root,
            package_trust,
            feature_flags,
            policy_rules,
            declarative_hooks,
            launch,
            mounts,
            inspector_port,
        } = assembly.into_parts();
        Self {
            settings,
            flag_settings_path,
            mcp_startup,
            session_root,
            package_trust,
            feature_flags,
            policy_rules,
            write_telemetry: None,
            tool_telemetry: None,
            declarative_hooks,
            launch,
            agent_kernel: super::AgentKernelStartup::default(),
            mounts,
            inspector_port,
        }
    }
}

struct StartupBackup {
    database_path: std::path::PathBuf,
    backup_directory: std::path::PathBuf,
    backup_profile: codeagent_plugin_configuration_and_feature_flags::Backup,
}

struct StartupLogin<'a> {
    profile: &'a Profile,
    extension: PlatformLoginExtension,
}

impl StartupLogin<'_> {
    async fn mount(self, service: &mut LocalService) -> io::Result<()> {
        let loader = service.runtime.plugin_host().await?;
        let mount = mount_platform_login(
            loader,
            &service.runtime.context(),
            &service.data_dir,
            service.instance_lock.clone(),
            &self.profile.security.platform_login,
            Duration::from_secs(self.profile.runtime.health_probe_deadline_seconds),
            self.extension,
            None,
        )
        .await?;
        service.platform_login = Some(mount);
        Ok(())
    }
}

impl LocalService {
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

    /// 使用宿主提交的装配扩展启动 Core；扩展在默认装配计划前后执行。
    pub async fn open_with_assembly(
        data_dir: &Path,
        addr: SocketAddr,
        bearer: &str,
        profile: &Profile,
        assembly: HostAssembly,
    ) -> io::Result<Self> {
        super::AssemblyRequest::new(data_dir, addr, bearer)
            .with_profile(profile.clone())
            .with_assembly(assembly)
            .open(async |_: &mut Self| Ok(()), |_| Ok(()))
            .await
    }

    /// Start an embedded Core with a provider selected by its trusted host.
    pub async fn open_with_feature_flag_provider(
        data_dir: &Path,
        addr: SocketAddr,
        bearer: &str,
        profile: &Profile,
        feature_flags: FeatureFlagStartup,
    ) -> io::Result<Self> {
        Self::open_with_assembly(
            data_dir,
            addr,
            bearer,
            profile,
            HostAssembly::default().with_feature_flags(feature_flags),
        )
        .await
    }

    /// 使用可信宿主提供的能力启动 Core，并在启动装配阶段挂载声明式 Hooks。
    ///
    /// `CodeAgentHooksConfig` 中的宿主负责工作区信任、命令或 HTTP 执行、回调及结果投递。
    /// Core 只负责把 Hooks 插件接入同一 Cordis Runtime 和工具作用域。
    pub async fn open_with_declarative_hooks(
        data_dir: &Path,
        addr: SocketAddr,
        bearer: &str,
        profile: &Profile,
        hooks: CodeAgentHooksConfig,
    ) -> io::Result<Self> {
        Self::open_with_assembly(
            data_dir,
            addr,
            bearer,
            profile,
            HostAssembly::default().with_declarative_hooks(hooks),
        )
        .await
    }

    /// 返回启动阶段挂载的声明式 Hooks 服务。
    pub fn declarative_hooks(&self) -> Option<Arc<CodeAgentHooksService>> {
        self.runtime.service::<CodeAgentHooksService>().ok()
    }

    /// 将校验后的本机 Profile 应用到传输能力与 SQLite 快照策略。
    pub async fn open_with_profile(
        data_dir: &Path,
        addr: SocketAddr,
        bearer: &str,
        profile: &Profile,
    ) -> io::Result<Self> {
        Self::open_with_assembly(data_dir, addr, bearer, profile, HostAssembly::default()).await
    }

    /// 受信任启动器开启 AgentKernel 并行装配（默认关闭）。开启后内核代次
    /// 并行 active，但 v2 仍是唯一权威：不切流、不驱动公开执行、不改公开协议。
    pub async fn open_with_agent_kernel(
        data_dir: &Path,
        addr: SocketAddr,
        bearer: &str,
        profile: &Profile,
        agent_kernel: super::AgentKernelStartup,
    ) -> io::Result<Self> {
        Self::open_configured(
            data_dir,
            addr,
            bearer,
            profile,
            TrustedStartupPlugins {
                agent_kernel,
                ..Default::default()
            },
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
        rules: Vec<codeagent_plugin_security_checks::PolicyRule>,
    ) -> io::Result<Self> {
        let assembly = HostAssembly::default().with_policy_rules(rules);
        let assembly = match package_trust {
            Some(trust) => assembly.with_package_trust(trust),
            None => assembly,
        };
        Self::open_with_assembly(data_dir, addr, bearer, profile, assembly).await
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
            HostAssembly::default().with_package_trust(plugin_trust),
            prepare_runtime,
            prepare_credentials,
        )
        .await
    }

    pub(crate) async fn open_configured(
        data_dir: &Path,
        addr: SocketAddr,
        bearer: &str,
        profile: &Profile,
        plugins: impl Into<TrustedStartupPlugins>,
        prepare_runtime: impl AsyncFnOnce(&mut Self) -> io::Result<()>,
        prepare_credentials: impl FnOnce(&Self) -> io::Result<()>,
    ) -> io::Result<Self> {
        let TrustedStartupPlugins {
            session_root,
            settings,
            flag_settings_path,
            mcp_startup,
            package_trust,
            feature_flags,
            policy_rules,
            write_telemetry,
            tool_telemetry,
            declarative_hooks,
            launch,
            agent_kernel,
            mounts,
            inspector_port,
        } = plugins.into();
        let plugin_inventory_trust = package_trust.clone();
        // 计划先于挂载：在获取实例资源前完成合并、校验与排序。
        let schedule = assembly_plan::schedule(mounts)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error))?;
        let mut feature_flags = feature_flags;
        let mut declarative_hooks = declarative_hooks;
        let login_extension = take_extension();
        Self::validate_startup_access(data_dir, addr, bearer, profile)?;

        let data_dir = std::path::absolute(data_dir)?;
        let database_path = data_dir.join("db").join("codeagent.sqlite");
        let backup_directory = data_dir.join("backups");
        let service_data_dir = data_dir.clone();
        // Discovery and HTTP must identify the same owner, including after credential renewal.
        let mut boot_nonce = [0_u8; 16];
        getrandom::fill(&mut boot_nonce).map_err(io::Error::other)?;
        let backup_profile = profile.backup.clone();
        let backup_status = backup_status::BackupStatus::default();
        let snapshot_wake = Arc::new(tokio::sync::Notify::new());
        let sqlite_snapshot_wake = snapshot_wake.clone();
        let recovered_backup_status = backup_status.clone();
        let runtime_profile = profile.runtime.clone();
        let bearer = bearer.to_owned();
        let transport = profile.transport.clone();
        let bucket = rate_limit::TokenBucket::new(&profile.rate_limit)?;
        let storage = profile.storage.clone();
        let queue_limit = usize::from(profile.session.queue_limit);
        let agent_kernel_startup = agent_kernel;
        let StartupStorage {
            store,
            verified_backup_recovery_started,
            instance_lock,
            status_file,
            plugin_inventory,
            http_plugin,
            deletion_fence,
            builtin_reattachment,
        } = tokio::task::spawn_blocking(move || {
            StartupStorage::open(
                &data_dir,
                addr,
                package_trust,
                storage,
                queue_limit,
                sqlite_snapshot_wake,
                recovered_backup_status,
            )
        })
        .await
        .map_err(io::Error::other)??;
        let recovered = verified_backup_recovery_started.is_some();
        let backup_status = backup_status.with_deletion_fence(deletion_fence.clone());

        let instance_lock = Arc::new(instance_lock);
        let recovery_lock = instance_lock.clone();
        let recovery_inventory = plugin_inventory.clone();
        let mut runtime = BuiltinRuntime::new().with_instance_lock(instance_lock.clone());
        if std::env::var_os("CODEAGENT_BOOTSTRAP_ACCEPTANCE_TRACE").as_deref()
            == Some(std::ffi::OsStr::new("1"))
        {
            let ready = std::sync::Mutex::new(std::collections::HashSet::new());
            runtime = runtime.with_lifecycle_observer(move |phase, id| {
                let mut ready = ready
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if phase == "mount" {
                    ready.remove(id);
                }
                if phase == "ready" && !ready.insert(id.clone()) {
                    return;
                }
                eprintln!(
                    "bootstrap-acceptance {}",
                    serde_json::json!({"phase": phase, "plugin": id.as_str()})
                );
            });
        }
        // 先完成 Cordis 装配。后续任一步失败时，使用同一个 Runtime 逆序退役已挂载插件。
        let init = async {
            super::builtin_runtime::initialize(
                &mut runtime,
                &service_data_dir,
                launch,
                inspector_port,
            )
            .await?;
            runtime
                .mount_service::<_, CurrentValueRegistrationService>(
                    CurrentValuesPlugin,
                    crate::observability::export_meter(),
                )
                .await?;
            let http = runtime
                .mount_service::<_, core_runtime_services::http_server::HttpServerService>(
                    http_plugin,
                    (),
                )
                .await?;
            runtime
                .mount_handle(
                    PluginId::from(SdkHttpAdapterPlugin::NAME),
                    SdkHttpAdapterPlugin,
                    conversions::routes(),
                )
                .await?
                .ready()
                .await
                .map_err(io::Error::other)?;
            let store = if recovered {
                store
            } else {
                let telemetry = runtime
                    .mount_service::<_, StorageTelemetryService>(
                        StorageTelemetryPlugin,
                        write_telemetry.or_else(default_write_telemetry),
                    )
                    .await?;
                crate::observability::storage_metrics::write_telemetry::attach(
                    &telemetry,
                    store.with_runtime_health(),
                )
            };
            let id = PluginId::from(PersistenceService::NAME);
            runtime
                .mount(
                    id.clone(),
                    codeagent_plugin_session_management::storage::SqliteStoragePlugin,
                    store,
                )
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
            let context = runtime.context();
            store.set_fact_emitter(Arc::new(move |fact| {
                let _ = context
                    .emit::<sdk_integration_contracts::services::sse_event::SessionFactEvent>(
                        sdk_integration_contracts::services::sse_event::SessionFactEvent {
                            fact: fact.clone(),
                        },
                    );
            }));
            runtime
                .mount_service::<_, crate::events::EventReadService>(
                    crate::events::EventReadPlugin,
                    persistence.clone(),
                )
                .await?;
            let live_progress = super::live_progress::LiveProgress::default();
            mount_sse_event_bus_at(
                &mut runtime,
                service_data_dir.join("events"),
                live_progress.clone(),
            )
            .await?;
            runtime
                .mount_service::<_, crate::mock_runtime::recovery::RecoveryEvidenceService>(
                    crate::mock_runtime::recovery::RecoveryEvidencePlugin,
                    crate::persistence::SNAPSHOT_SCHEMA_VERSION.into(),
                )
                .await?;
            let mut state = ServerState::with_storage(store.clone());
            state.host.boot_id = hex::encode(boot_nonce);
            state.host.live_progress = live_progress;
            state.execution_host.agent_kernel_startup = agent_kernel_startup;
            let mut runtime_mounts = runtime_plugins::RuntimeMounts::default();
            state.bind_lifecycle_context(runtime.context());
            if launch.is_interactive() {
                let journal = super::execution_recovery::Journal::open(&service_data_dir)?
                    .with_device_store(store.clone());
                session_profiles::mount(
                    &mut runtime,
                    &service_data_dir,
                    journal.requirements().clone(),
                )
                .await?;
                use agent_runtime_contracts::services::execution_and_scheduling::AgentRecoveryService;
                use core_runtime_services::recovery::WorkspaceReviewService;
                let service = Arc::new(AgentRecoveryService { api: Box::new(journal.clone()) });
                let review = Arc::new(WorkspaceReviewService(Arc::new(journal.clone())));
                use session_state_contracts::QueueRecoveryService;
                runtime.mount_service::<_, QueueRecoveryService>(
                    cordis_rs::sdk::FunctionPlugin::new(
                        QueueRecoveryService::NAME,
                        |ctx: cordis_rs::PluginRunContext, service: Arc<QueueRecoveryService>| async move {
                            ctx.provide(service).map_err(io::Error::other)?;
                            Ok::<_, io::Error>(())
                        },
                    ),
                    QueueRecoveryService(Arc::new(journal.clone())),
                ).await?;
                runtime
                    .mount_service::<_, AgentRecoveryService>(
                        codeagent_plugin_agent_runtime::RecoveryPlugin,
                        (service, review),
                    )
                    .await?;
                state.host.execution_recovery = Some(journal);
            }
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
                    tracing::debug!(phase = ?core_runtime_services::shutdown::LifecyclePhase::Recovery, "Core lifecycle phase entered");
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
                runtime_plugins::retire(&mut runtime, &mut runtime_mounts, &mut state).await?;
                state.disable_policy();
            } else {
                // Settings starts before the environment service. Only the user settings.json
                // location is overridden, leaving the data and extension roots untouched.
                let settings_dir = std::env::var_os("CODEAGENT3_SETTINGS_DIR").map(PathBuf::from);
                let model_services = runtime.context();
                runtime
                    .mount_service::<_, SettingsProvider>(
                        SettingsPlugin::with_user_settings_dir(settings_dir)
                            .with_model_lookup(move || model_services.get().ok())
                            .with_workspace_resolver(crate::model_scope::settings_workspace_resolver(
                                persistence.as_ref().clone(),
                                runtime.context(),
                            ))
                            .with_startup_settings(settings),
                        None,
                    )
                    .await?;
                state.desktop_install_bin = crate::model_http::desktop_install_bin();
                runtime
                    .mount_service::<_, ToolTelemetryService>(
                        ToolTelemetryPlugin,
                        tool_telemetry.or_else(default_tool_telemetry),
                    )
                    .await?;
                critical_services::mount_execution_services(&mut runtime, &mut state, policy_rules)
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
            // 核心服务已经在进入计划执行前挂载完成；按合并后的计划执行其余条目。
            let mut schedule = schedule;
            let flag_slot = configuration_and_feature_flags_contracts::services::feature_flags::FeatureFlagSdk::NAME;
            let mut flag_replacement = assembly_plan::take_replacement(&mut schedule, flag_slot);
            let mut skill_replacement = assembly_plan::take_replacement(
                &mut schedule,
                skill_command_contracts::SkillCatalogService::NAME,
            );
            let mut pending_replacements = Vec::new();
            for entry in schedule {
                let assembly_plan::ScheduledEntry {
                    plugin_id,
                    mount,
                    replacement,
                } = entry;
                match plugin_id.as_str() {
                    assembly_plan::CORE_SERVICES_ID => {}
                    assembly_plan::DEFAULT_PLUGINS_ID => {
                        if maintenance {
                            continue;
                        }
                        runtime_plugins::mount(
                            &mut runtime,
                            &mut state,
                            &mut runtime_mounts,
                            startup_profile
                                .as_ref()
                                .map(hot_profile::StartupProfile::publication),
                            &service_data_dir,
                            deletion_fence.clone(),
                            session_root.as_deref(),
                            flag_settings_path.as_deref(),
                            mcp_startup.clone(),
                            feature_flags.take(),
                            flag_replacement.take(),
                            skill_replacement.take(),
                            plugin_inventory_trust.clone(),
                        )
                        .await?;
                        if let Some(config) = declarative_hooks.take() {
                            let tools = state.tool_runtime.as_ref().ok_or_else(|| {
                                io::Error::other(
                                    "tool runtime must be mounted before declarative hooks",
                                )
                            })?;
                            runtime
                                .mount_service::<_, CodeAgentHooksService>(
                                    CodeAgentHooksPlugin::with_tool_scope(
                                        tools.authority.root_scope(),
                                    ),
                                    config,
                                )
                                .await?;
                        }
                        // 持久 Turn 由 V1 内核直接执行；V2 Runtime 在模型服务发布之后由各服务入口挂载。
                        let devices = runtime
                            .mount_service::<_, crate::device_credentials::DeviceCredentials>(
                                crate::device_credentials::DeviceCredentialsPlugin,
                                instance_lock.clone(),
                            )
                            .await?;
                        state.devices = Some(devices.as_ref().clone());
                    }
                    assembly_plan::EDGE_ID => {
                        runtime
                            .mount_service::<_, edge_plugin::EdgeService>(
                                edge_plugin::EdgePlugin,
                                (),
                            )
                            .await?;
                    }
                    _ => {
                        // 维护模式与现状一致：不执行宿主装配，只保留诊断与边缘入口。
                        if !maintenance {
                            if let Some(default_plugin_id) = replacement
                            {
                                if runtime.unmount(&default_plugin_id).await? {
                                    if let Some(mount) = mount {
                                        run_host_mount(
                                            mount,
                                            &mut runtime,
                                            &service_data_dir,
                                        )
                                        .await?;
                                    }
                                } else if assembly_plan::is_default_plugin(&default_plugin_id) {
                                    // 服务阶段才挂载的默认插件此刻不在册；保留到服务阶段处理。
                                    let Some(mount) = mount else {
                                        return Err(io::Error::new(
                                            io::ErrorKind::InvalidInput,
                                            format!(
                                                "cannot replace plugin `{default_plugin_id}`: no mounted plugin has that ID"
                                            ),
                                        ));
                                    };
                                    pending_replacements.push(PendingReplacement {
                                        default_plugin_id,
                                        mount,
                                    });
                                } else {
                                    return Err(io::Error::new(
                                        io::ErrorKind::InvalidInput,
                                        format!(
                                            "cannot replace plugin `{default_plugin_id}`: no mounted plugin has that ID"
                                        ),
                                    ));
                                }
                            } else if let Some(mount) = mount {
                                run_host_mount(
                                    mount,
                                    &mut runtime,
                                    &service_data_dir,
                                )
                                .await?;
                            }
                        }
                    }
                }
            }
            if !pending_replacements.is_empty() {
                let plugin = cordis_rs::sdk::FunctionPlugin::new(
                    PendingReplacements::NAME,
                    |ctx: cordis_rs::PluginRunContext, pending: Arc<PendingReplacements>| async move {
                        ctx.provide(pending).map_err(io::Error::other)?;
                        Ok::<_, io::Error>(())
                    },
                );
                runtime
                    .mount_service::<_, PendingReplacements>(
                        plugin,
                        PendingReplacements::new(pending_replacements),
                    )
                    .await?;
            }
            // 浏览器认证与浏览器连接路由随当前代次登记；登记失败会阻止服务启动。
            let stream_state = state.clone();
            let stream: BrowserStreamHandler = Arc::new(move |request| {
                Box::pin(crate::events::stream_events_browser_websocket.call(
                    request,
                    stream_state.clone(),
                ))
            });
            runtime
                .mount_handle(
                    PluginId::from(BrowserRoutesPlugin::NAME),
                    BrowserRoutesPlugin,
                    BrowserRoutesConfig {
                        stream,
                        websocket: transport.websocket,
                    },
                )
                .await?
                .ready()
                .await
                .map_err(io::Error::other)?;
            // 托管模式由 HTTP 代次登记 reload/dispose；独立路由仍由 router() 直接合并。
            let lifecycle_context = runtime.context().clone();
            let publish_context = lifecycle_context.clone();
            let auth_token = state.auth_token.clone();
            let devices = state.devices.clone();
            runtime
                .mount_handle(
                    PluginId::from(codeagent_plugin_http_server::LIFECYCLE_ROUTES_ID),
                    codeagent_plugin_http_server::LifecycleRoutesPlugin {
                        config:
                            codeagent_plugin_http_server::LifecycleRoutesConfig {
                                context: Some(lifecycle_context),
                                allows_write: Arc::new(move |headers| {
                                    ServerState::identify_with_credentials(
                                        auth_token.as_deref(),
                                        devices.as_ref(),
                                        headers,
                                        crate::device_credentials::TokenScope::Write,
                                    )
                                    .is_some()
                                }),
                                publish: Arc::new(move |event: codeagent_plugin_http_server::LifecycleEvent| {
                                    use core_runtime_services::event_scopes::EventScopesService;
                                    if let Ok(scopes) = publish_context.get::<EventScopesService>()
                                        && let Ok(directory) = scopes.call(|service, _| service.clone())
                                    {
                                        let event_type = event.event_type;
                                        let payload = event.payload;
                                        // 进程级生命周期事实改走统一信封：经 process
                                        // binding 落账并带 global_delivery（目标 8）。
                                        // 同步闭包不能等回执，派发后即返回。
                                        tokio::spawn(async move {
                                            if let Err(error) = crate::service::process_events::publish(
                                                &directory,
                                                event_type,
                                                payload,
                                            )
                                            .await
                                            {
                                                tracing::warn!(
                                                    target: crate::service::process_events::LOG_TARGET,
                                                    event_type,
                                                    "error.type" = crate::service::process_events::error_type(error),
                                                    "server lifecycle event publication failed"
                                                );
                                            }
                                        });
                                    }
                                }),
                            },
                    },
                    (),
                )
                .await?
                .ready()
                .await
                .map_err(io::Error::other)?;
            Ok((state, runtime_mounts, maintenance, startup_profile, recovery_summary, http))
        }
        .await;
        match init {
            Ok((state, runtime_mounts, maintenance, startup_profile, recovery_summary, http)) => {
                let profile_publication = startup_profile
                    .as_ref()
                    .map(hot_profile::StartupProfile::publication);
                let bucket_and_profile = if let Some(profile) = profile_publication.as_ref() {
                    let effective = profile.current();
                    (|| {
                        let managed = runtime
                            .service::<codeagent_plugin_configuration_and_feature_flags::ProfileService>()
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
                let service = Self {
                    state,
                    runtime_mounts,
                    snapshot_wake,
                    data_dir: service_data_dir,
                    http,
                    instance_lock,
                    platform_login: None,
                    runtime,
                    readiness: super::StartupReadiness::default(),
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
                    release_query: None,
                    authenticated_user_profile: None,
                    pre_ready_status: None,
                    startup_reason: ReasonCode::Ready,
                    startup_profile_publication: profile_publication,
                    plugin_inventory,
                    installed_worker: None,
                    plugin_admin: None,
                    wasi_online: None,
                    checkpoint_key: None,
                    deletion_fence,
                };
                service
                    .finish_startup(
                        prepare_runtime,
                        prepare_credentials,
                        recovered,
                        startup_profile,
                        StartupBackup {
                            database_path,
                            backup_directory,
                            backup_profile,
                        },
                        StartupLogin {
                            profile,
                            extension: login_extension,
                        },
                    )
                    .await
            }
            Err(error) => {
                let _ = runtime.shutdown().await;
                report_status(&status_file, ReasonCode::RuntimeUnavailable);
                Err(error)
            }
        }
    }

    fn validate_startup_access(
        data_dir: &Path,
        addr: SocketAddr,
        bearer: &str,
        profile: &Profile,
    ) -> io::Result<()> {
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

        Ok(())
    }

    async fn finish_startup(
        self,
        prepare_runtime: impl AsyncFnOnce(&mut Self) -> io::Result<()>,
        prepare_credentials: impl FnOnce(&Self) -> io::Result<()>,
        recovered: bool,
        startup_profile: Option<hot_profile::StartupProfile>,
        StartupBackup {
            database_path,
            backup_directory,
            backup_profile,
        }: StartupBackup,
        login: StartupLogin<'_>,
    ) -> io::Result<Self> {
        let mut service = self;
        let maintenance = service.maintenance;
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
        let login_required =
            login.profile.security.platform_login.mode == PlatformLoginMode::Required;
        let mut login = Some(login);
        if login_required && !service.maintenance {
            // Runtime preparation can force recovery-only startup. Only writable
            // startup requires a provider, and the launcher publishes after it is ready.
            let ready = async {
                service
                    .verify_startup_recovery(&backup_directory, recovered)
                    .await?;
                if !service.maintenance
                    && let Some(login) = login.take()
                {
                    login.mount(&mut service).await?;
                }
                Ok(())
            }
            .await;
            if let Err(error) = ready {
                service.abort_startup(ReasonCode::RuntimeUnavailable).await;
                return Err(error);
            }
        }
        if let Err(error) = prepare_credentials(&service) {
            // 凭据失败仍持有实例锁，发布失败时保留上次成功启动时间。
            service.abort_startup(ReasonCode::InvalidCredential).await;
            return Err(error);
        }
        tracing::debug!(phase = ?core_runtime_services::shutdown::LifecyclePhase::WorkerStartup, "Core lifecycle phase entered");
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
                if let Some(login) = service.platform_login.take() {
                    login.close().await?;
                }
                runtime_plugins::retire(
                    &mut service.runtime,
                    &mut service.runtime_mounts,
                    &mut service.state,
                )
                .await?;
                critical_services::retire_execution_services(
                    &mut service.runtime,
                    &mut service.state,
                )
                .await?;
                if service.runtime.service::<CodeAgentHooksService>().is_ok() {
                    service
                        .runtime
                        .unmount(&PluginId::from(CodeAgentHooksService::NAME))
                        .await?;
                }
                service
                    .runtime
                    .unmount(&PluginId::from(SettingsProvider::NAME))
                    .await?;
                Ok(())
            }
            .await;
            if let Err(error) = retired {
                service.abort_startup(ReasonCode::RuntimeUnavailable).await;
                return Err(error);
            }
        }
        if !service.maintenance
            && let Some(login) = login
            && let Err(error) = login.mount(&mut service).await
        {
            service.abort_startup(ReasonCode::RuntimeUnavailable).await;
            return Err(error);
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
        service.backup = service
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
                        .service::<codeagent_plugin_configuration_and_feature_flags::ProfileService>()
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
            maintenance_notice::MaintenanceNotice::open(&notice_dir, maintenance, notice_lease)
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
            state.phase
                != codeagent_plugin_session_management::storage::OperatorMaintenancePhase::Ready
        });
        if !operator_paused
            && let Some(settlement) = service.startup_settlement()
            && let Err(error) = settlement.run().await
        {
            tracing::warn!(
                { "error.type" = crate::service::io_error_type(&error) },
                "startup effect reconciliation deferred"
            );
        }
        service.pre_ready_status = service.status_file.read().ok().flatten();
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
        service.startup_reason = reason;
        report_status(&service.status_file, reason);
        Ok(service)
    }

    /// 在宿主与凭据准备完毕后复核队列，避免把已改变的持久状态当作启动时的证据。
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
}

/// 装配工作区公开事件桥接与独立文件日志。
pub async fn mount_sse_event_bus(
    runtime: &mut BuiltinRuntime,
) -> io::Result<Arc<SseEventBusService>> {
    let journal =
        Arc::new(agent_event_journal::EventJournal::temporary().map_err(io::Error::other)?);
    mount_sse_event_bus_with_journal(runtime, journal, Default::default()).await
}

async fn mount_sse_event_bus_at(
    runtime: &mut BuiltinRuntime,
    directory: PathBuf,
    live_progress: super::live_progress::LiveProgress,
) -> io::Result<Arc<SseEventBusService>> {
    let journal = tokio::task::spawn_blocking(move || {
        agent_event_journal::EventJournal::open(agent_event_journal::JournalOptions::new(directory))
    })
    .await
    .map_err(io::Error::other)?
    .map_err(io::Error::other)?;
    mount_sse_event_bus_with_journal(runtime, Arc::new(journal), live_progress).await
}

async fn mount_sse_event_bus_with_journal(
    runtime: &mut BuiltinRuntime,
    journal: Arc<agent_event_journal::EventJournal>,
    live_progress: super::live_progress::LiveProgress,
) -> io::Result<Arc<SseEventBusService>> {
    use core_runtime_services::event_scopes::EventScopesService;
    let scopes = runtime
        .service::<EventScopesService>()
        .map_err(io::Error::other)?;
    // 内核发布接缝与总线桥接共用同一份作用域目录（会话/工作区/进程绑定的登记处）。
    let registry = scopes.0.clone();
    // 来源映射、模型保存端口与兼容发送头归同一插件代次，宿主只负责装配。
    let preview = live_progress.clone();
    let mappings = Vec::new();
    let catalog = super::public_events::catalog_for(&mappings).map_err(io::Error::other)?;
    runtime
        .mount_service::<_, PublicEventAdapters>(
            PublicEventAdaptersPlugin,
            codeagent_plugin_sdk_integration::plugin::public_events::PublicEventAdapterConfig {
                mappings,
            },
        )
        .await?;
    let output = runtime
        .context()
        .get::<sdk_integration_contracts::services::sse_output::SseOutputService>()
        .map_err(io::Error::other)?;
    let output: codeagent_plugin_sdk_integration::sse_event_bus::OutputConverter =
        Arc::new(move |frame| {
            output
                .call(|service, _| service.0.convert(frame))
                .map_err(|_| {
                    sdk_integration_contracts::services::sse_output::SseOutputError::Unavailable
                })?
        });
    let service = runtime
        .mount_service::<_, SseEventBusService>(
            SseEventBusPlugin,
            SseEventBusConfig {
                catalog,
                options: EventBusOptions {
                    journal: Some(journal),
                    ..Default::default()
                },
                scopes: Some(scopes),
                output: Some(output),
            },
        )
        .await?;
    preview.bind(&service)?;
    // PR-5：内核生产 EventSink 服务槽走作用域绑定的 cordis 事件路径（与统一信封
    // 同一条总线写线程），不再直连总线服务。
    runtime
        .mount_service::<_, codeagent_plugin_agent_kernel::AgentKernelEventSinkService>(
            codeagent_plugin_agent_kernel::AgentKernelEventSinkPlugin,
            codeagent_plugin_agent_kernel::AgentKernelEventSinkConfig {
                bus: std::sync::Arc::new(
                    core_bootstrap_agent_kernel::events::agent_kernel_sink::SsePublicationBus::new(
                        (*service).clone(),
                        registry,
                    ),
                ),
                workspace: None,
                contexts: None,
                // 启动期的临时出口：内核就绪后由生产装配以带完整配置的版本替换。
                tool_names: None,
                silent_sessions: None,
            },
        )
        .await?;
    Ok(service)
}
