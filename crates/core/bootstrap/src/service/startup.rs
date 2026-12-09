//! 处理本机服务启动和恢复。准备完成后才允许接纳请求。

use super::{
    LocalService, PersistenceService, ReasonCode, StatusFile, backup_scheduler, backup_status,
    builtin_runtime::BuiltinRuntime,
    critical_services, edge_plugin, hot_profile, lock_data_dir, maintenance_notice,
    operator_maintenance,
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
use codeagent_plugin_configuration_and_feature_flags::{Profile, SettingsPlugin};
use codeagent_plugin_extension_management::TrustedKeyRing;
use codeagent_plugin_hook_management::{CodeAgentHooksConfig, CodeAgentHooksPlugin};
use codeagent_plugin_sdk_integration::plugin::sdk_http_adapter::{
    SdkHttpAdapterPlugin, conversions,
};
use codeagent_plugin_sdk_integration::sse_event_bus::SseEventBusService;
use codeagent_plugin_sdk_integration::sse_event_bus::{
    ErasedMapping, EventBusOptions, EventMapping, Notification, NotificationScope,
    SseEventBusConfig, SseEventBusPlugin,
};
use codeagent_plugin_session_management::storage::{SqliteStore, StorageError};
use configuration_and_feature_flags_contracts::{
    config::PlatformLoginMode,
    services::{SettingsProvider, feature_flags::FeatureFlagProvider},
};
use cordis_rs::{FiberState, Service};
use core_contracts::PluginId;
use hook_management_contracts::services::CodeAgentHooksService;
use sdk_integration_contracts::services::sse_event::SessionFactEvent;
use std::{
    collections::HashMap,
    io,
    net::SocketAddr,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

mod storage;
use context_management_contracts::session::{Message, MessageBlock, MessageRole};
use storage::StartupStorage;

#[derive(Default)]
/// Feature-flag configuration supplied by a trusted product entry point.
pub struct FeatureFlagStartup {
    /// In-process provider. The default uses only Core's overrides and defaults.
    pub provider: Option<Arc<dyn FeatureFlagProvider>>,
    /// Explicit polling interval. Zero disables periodic polling.
    pub refresh_interval: Option<Duration>,
}

pub(crate) type FeatureFlagStartupFactory = Box<dyn FnOnce() -> FeatureFlagStartup + Send>;

/// 可信启动器提供的扩展配置，YAML Profile 只配置已由代码接受的能力。
pub(crate) struct TrustedStartupPlugins {
    /// 可信启动器的插件包信任根，生命周期跟随本次 Cordis 挂载。
    pub(super) package_trust: Option<TrustedKeyRing>,
    pub(super) feature_flags: Option<FeatureFlagStartupFactory>,
    pub(super) policy_rules: Vec<codeagent_plugin_security_checks::PolicyRule>,
    pub(super) write_telemetry: Option<WriteTelemetrySink>,
    pub(super) tool_telemetry: Option<ToolTelemetrySink>,
    /// 可信宿主提供的声明式 Hooks 配置。存在时在 Core 启动阶段挂载。
    pub(super) declarative_hooks: Option<CodeAgentHooksConfig>,
}

impl Default for TrustedStartupPlugins {
    fn default() -> Self {
        Self {
            package_trust: None,
            feature_flags: None,
            policy_rules: Vec::new(),
            write_telemetry: None,
            tool_telemetry: None,
            // 默认生产装配挂载声明式 Hooks：宿主能力由 Core 自己提供，注册项全部来自 settings。
            declarative_hooks: Some(CodeAgentHooksConfig::native(
                Arc::new(super::hook_host::CoreHookHost),
                Vec::new(),
            )),
        }
    }
}

impl TrustedStartupPlugins {
    pub(crate) fn for_cli(
        package_trust: TrustedKeyRing,
        feature_flags: Option<FeatureFlagStartupFactory>,
    ) -> Self {
        Self {
            package_trust: Some(package_trust),
            feature_flags,
            ..Self::default()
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
        let mount = mount_platform_login(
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

    /// Start an embedded Core with a provider selected by its trusted host.
    pub async fn open_with_feature_flag_provider(
        data_dir: &Path,
        addr: SocketAddr,
        bearer: &str,
        profile: &Profile,
        feature_flags: FeatureFlagStartup,
    ) -> io::Result<Self> {
        Self::open_configured(
            data_dir,
            addr,
            bearer,
            profile,
            TrustedStartupPlugins {
                feature_flags: Some(Box::new(move || feature_flags)),
                ..Default::default()
            },
            async |_: &mut Self| Ok(()),
            |_| Ok(()),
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
        Self::open_configured(
            data_dir,
            addr,
            bearer,
            profile,
            TrustedStartupPlugins {
                declarative_hooks: Some(hooks),
                ..Default::default()
            },
            async |_: &mut Self| Ok(()),
            |_| Ok(()),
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
        rules: Vec<codeagent_plugin_security_checks::PolicyRule>,
    ) -> io::Result<Self> {
        codeagent_plugin_security_checks::validate_rules(rules.iter().cloned())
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

    pub(crate) async fn open_configured(
        data_dir: &Path,
        addr: SocketAddr,
        bearer: &str,
        profile: &Profile,
        plugins: TrustedStartupPlugins,
        prepare_runtime: impl AsyncFnOnce(&mut Self) -> io::Result<()>,
        prepare_credentials: impl FnOnce(&Self) -> io::Result<()>,
    ) -> io::Result<Self> {
        let login_extension = take_extension();
        Self::validate_startup_access(data_dir, addr, bearer, profile)?;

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
        let storage = profile.storage.clone();
        let queue_limit = usize::from(profile.session.queue_limit);
        let package_trust = plugins.package_trust;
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
        // 先完成 Cordis 装配。后续任一步失败时，使用同一个 Runtime 逆序退役已挂载插件。
        let init = async {
            super::builtin_runtime::initialize(&mut runtime, &service_data_dir).await?;
            let http = runtime.mount_service::<_, core_runtime_services::http_server::HttpServerService>(http_plugin, ()).await?;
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
                        plugins.write_telemetry.or_else(default_write_telemetry),
                    )
                    .await?;
                crate::observability::storage_metrics::write_telemetry::attach(
                    &telemetry,
                    store.with_runtime_health(),
                )
            };
            let id = PluginId::from(PersistenceService::NAME);
            runtime
                .mount(id.clone(), codeagent_plugin_session_management::storage::SqliteStoragePlugin, store)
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
            // SSE 事件总线与事件读取共用可信持久化；维护模式下保持可用，
            // 业务插件退役不影响事件流的汇聚与分发。
            let event_bus =
                mount_sse_event_bus(&mut runtime, &store).await?;
            let recovery_evidence = runtime
                .mount_service::<_, codeagent_plugin_agent_runtime::v1::recovery::RecoveryEvidenceService>(
                    codeagent_plugin_agent_runtime::v1::recovery::RecoveryEvidencePlugin,
                    crate::persistence::SNAPSHOT_SCHEMA_VERSION.into(),
                )
                .await?;
            let mut state = ServerState::with_storage(store.clone());
            state.bind_verified_event_reader(reader);
            state.bind_sse_event_bus(event_bus);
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
                runtime_plugins::retire(&mut runtime, &mut state).await?;
                state.disable_policy();
            } else {
                runtime
                    .mount_service::<_, SettingsProvider>(SettingsPlugin, None)
                    .await?;
                state.global_settings = Some(runtime.context().get().map_err(io::Error::other)?);
                state.desktop_install_bin = crate::model_http::desktop_install_bin();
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
                    plugins.feature_flags.map_or_else(FeatureFlagStartup::default, |factory| factory()),
                )
                .await?;
                if let Some(config) = plugins.declarative_hooks {
                    let tools = state.tool_runtime.as_ref().ok_or_else(|| {
                        io::Error::other("tool runtime must be mounted before declarative hooks")
                    })?;
                    runtime
                        .mount_service::<_, CodeAgentHooksService>(
                            CodeAgentHooksPlugin::with_tool_scope(tools.authority.root_scope()),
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
            runtime.mount_service::<_, edge_plugin::EdgeService>(edge_plugin::EdgePlugin, ()).await?;
            Ok((state, maintenance, startup_profile, recovery_summary, http))
        }
        .await;
        match init {
            Ok((state, maintenance, startup_profile, recovery_summary, http)) => {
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
                let subprocess_host = state.subprocess_host.clone();
                let service = Self {
                    state,
                    snapshot_wake,
                    data_dir: service_data_dir,
                    http,
                    instance_lock,
                    platform_login: None,
                    runtime,
                    subprocess_host,
                    sdk_ready: None,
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
                runtime_plugins::retire(&mut service.runtime, &mut service.state).await?;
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
            tracing::warn!(%error, "startup effect reconciliation deferred");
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

/// 装配纯实时通知总线：声明会话事实、权限与上下文领域事件的映射，并接线事实发射器。
pub async fn mount_sse_event_bus(
    runtime: &mut BuiltinRuntime,
    store: &SqliteStore,
) -> io::Result<Arc<SseEventBusService>> {
    let mut mappings = vec![session_fact_mapping()];
    let sessions = Arc::new(ServiceSessions::default());
    mappings.extend(permission_event_mappings(
        Arc::new(store.clone()),
        Arc::clone(&sessions),
    ));
    mappings.extend(question_event_mappings(Arc::new(store.clone())));
    mappings.extend(task_event_mappings(
        Arc::new(store.clone()),
        Arc::clone(&sessions),
    ));
    mappings.extend(context_event_mappings(Arc::new(store.clone()), sessions));
    let service = runtime
        .mount_service::<_, SseEventBusService>(
            SseEventBusPlugin,
            SseEventBusConfig {
                mappings,
                options: EventBusOptions::default(),
                source: Some(Arc::new(store.clone())),
            },
        )
        .await?;
    // 会话事实发射器：存储事务提交成功后经 Cordis 上下文 emit 领域事件，
    // 总线映射监听并翻译为通知；业务插件零 SSE 知识。
    let context = runtime.context();
    store.set_fact_emitter(Arc::new(move |fact| {
        if let Err(error) =
            context.emit::<SessionFactEvent>(SessionFactEvent { fact: fact.clone() })
        {
            tracing::warn!(target: "codeagent_sse_event_bus", %error, "session_fact_emit_failed");
        }
    }));
    Ok(service)
}

/// 会话事实映射：事实词表 → 通知类型翻译，词汇治理收口在此。
fn session_fact_mapping() -> ErasedMapping {
    EventMapping::<SessionFactEvent>::new("session_fact", None, project_session_fact).into()
}

fn session_fact_event_type(fact: &str) -> &'static str {
    match fact {
        "ApprovalRequested" => "permission.asked",
        "SessionArchived" => "session.archived",
        "SessionRestored" => "session.restored",
        "SessionDeleted" => "session.deleted",
        "TurnCompleted" => "task.completed",
        "TurnFailed" | "TurnFailedAfterReconciliation" => "task.failed",
        _ => "session.event",
    }
}

/// 事件内容以 SDK 定义的字段为准，再补上内部事件的附加字段。
/// SDK 要求的字段由 SDK 类型给出，附加字段不覆盖同名的 SDK 字段。
fn sdk_event_payload<T: serde::Serialize>(
    sdk: T,
    extra: &serde_json::Value,
) -> Option<serde_json::Value> {
    let mut value = serde_json::to_value(sdk).ok()?;
    if let (Some(object), Some(extra)) = (value.as_object_mut(), extra.as_object()) {
        for (key, item) in extra {
            object.entry(key.clone()).or_insert_with(|| item.clone());
        }
    }
    Some(value)
}

/// `permission.timeout`：SDK 要求 `requestId` 和 `reason`；内部事件用的是 `requestID`，两者都保留。
fn permission_timeout_payload(
    properties: &codeagent_plugin_permission::contracts::services::permission::events::PermissionTimeoutProperties,
) -> Option<serde_json::Value> {
    let extra = serde_json::to_value(properties).ok()?;
    sdk_event_payload(
        core_wire::events::permission::EventPermissionTimeoutProperties {
            request_id: properties.request_id.clone(),
            reason: properties.reason.clone(),
        },
        &extra,
    )
}

/// `permission.mode_changed`：字段按 SDK 定义，附带内部的时间戳。
fn permission_mode_changed_payload(
    properties: &codeagent_plugin_permission::contracts::services::permission::events::PermissionModeChangedProperties,
) -> Option<serde_json::Value> {
    let extra = serde_json::to_value(properties).ok()?;
    sdk_event_payload(
        core_wire::events::permission::EventPermissionModeChangedProperties {
            session_id: properties.session_id.clone(),
            mode: properties.mode.clone(),
            available: Some(properties.available),
            unavailable_reason: properties.unavailable_reason.clone(),
        },
        &extra,
    )
}

/// 权限插件在 Cordis 事件总线上广播的权限通知：转入事件通道，推送给客户端。
/// 实例级事件流按会话的目录过滤，所以这里按负载里的会话 ID 查出目录；查不到会话时按
/// 全局通知发布，只进入全局事件流。
fn complete_tool_message_id(
    sessions: &ServiceSessions,
    session_id: &str,
    payload: &mut serde_json::Value,
) {
    let Some(tool) = payload.get_mut("tool") else {
        return;
    };
    let has_message = tool
        .get("messageID")
        .and_then(serde_json::Value::as_str)
        .is_some_and(|id| !id.is_empty());
    if has_message {
        return;
    }
    let message_id = tool
        .get("callID")
        .and_then(serde_json::Value::as_str)
        .and_then(|call_id| sessions.message_for_tool_call(session_id, call_id));
    match message_id {
        Some(message_id) => tool["messageID"] = serde_json::Value::String(message_id),
        None => *tool = serde_json::Value::Null,
    }
}

fn permission_event_mappings(
    store: Arc<SqliteStore>,
    sessions: Arc<ServiceSessions>,
) -> Vec<ErasedMapping> {
    use codeagent_plugin_permission::contracts::services::permission::events::{
        PermissionAsked, PermissionModeChanged, PermissionReplied, PermissionRulesUpdated,
        PermissionTimeout,
    };
    fn notification<E>(
        event_type: &'static str,
        store: &SqliteStore,
        sessions: &ServiceSessions,
        session_id: String,
        payload: serde_json::Value,
    ) -> Option<Notification>
    where
        E: cordis_rs::Event<Output = ()>,
    {
        let scope = match store
            .session_directory(&session_id)
            .ok()
            .flatten()
            .or_else(|| {
                sessions
                    .get(&session_id)
                    .map(|session| session.cwd.to_string_lossy().into_owned())
            }) {
            Some(directory) => NotificationScope::Session {
                session_id,
                directory: Some(directory),
            },
            None => NotificationScope::Global,
        };
        Some(Notification {
            event_type,
            scope,
            parent_session_id: None,
            payload,
        })
    }
    let asked = {
        let store = store.clone();
        let sessions = Arc::clone(&sessions);
        EventMapping::<PermissionAsked>::new("permission_asked", None, move |properties| {
            let session_id = properties.session_id.clone();
            let mut payload = serde_json::to_value(properties).ok()?;
            complete_tool_message_id(&sessions, &session_id, &mut payload);
            notification::<PermissionAsked>(
                "permission.asked",
                &store,
                &sessions,
                session_id,
                payload,
            )
        })
        .into()
    };
    let replied = {
        let store = store.clone();
        let sessions = Arc::clone(&sessions);
        EventMapping::<PermissionReplied>::new("permission_replied", None, move |properties| {
            notification::<PermissionReplied>(
                "permission.replied",
                &store,
                &sessions,
                properties.session_id.clone(),
                serde_json::to_value(properties).ok()?,
            )
        })
        .into()
    };
    let timeout = {
        let store = store.clone();
        let sessions = Arc::clone(&sessions);
        EventMapping::<PermissionTimeout>::new("permission_timeout", None, move |properties| {
            notification::<PermissionTimeout>(
                "permission.timeout",
                &store,
                &sessions,
                properties.session_id.clone(),
                permission_timeout_payload(properties)?,
            )
        })
        .into()
    };
    // 会话权限模式切换。
    let mode_changed = {
        let store = store.clone();
        let sessions = Arc::clone(&sessions);
        EventMapping::<PermissionModeChanged>::new(
            "permission_mode_changed",
            None,
            move |properties| {
                notification::<PermissionModeChanged>(
                    "permission.mode_changed",
                    &store,
                    &sessions,
                    properties.session_id.clone(),
                    permission_mode_changed_payload(properties)?,
                )
            },
        )
        .into()
    };
    // 规则更新：规则属于某个会话时按会话路由；工作区级的规则没有会话，只进入全局事件流。
    let rules_updated = {
        let store = store.clone();
        let sessions = Arc::clone(&sessions);
        EventMapping::<PermissionRulesUpdated>::new(
            "permission_rules_updated",
            None,
            move |properties| {
                notification::<PermissionRulesUpdated>(
                    "permission.rules_updated",
                    &store,
                    &sessions,
                    properties.session_id.clone(),
                    serde_json::to_value(properties).ok()?,
                )
            },
        )
        .into()
    };
    vec![asked, replied, timeout, mode_changed, rules_updated]
}

/// 任务通知映射：`task.started` / `task.progress` / `task.notification` /
/// `task.subagent_idle` 按会话路由。
///
/// 任务状态只存在于进程内的注册表，事件直接来自后台任务插件，不经过会话存储；
/// 这里只用会话目录决定通知范围。目录先查会话存储，再查仅在会话服务中登记的会话，
/// 两者都没有时才进入全局流。
fn task_event_mappings(
    store: Arc<SqliteStore>,
    sessions: Arc<ServiceSessions>,
) -> Vec<ErasedMapping> {
    use codeagent_plugin_task_jobs::plugin::jobs::{
        TaskNotification, TaskProgress, TaskStarted, TaskSubagentIdle,
    };
    fn notification<E>(
        event_type: &'static str,
        store: &SqliteStore,
        sessions: &ServiceSessions,
        session_id: String,
        parent_session_id: Option<String>,
        payload: serde_json::Value,
    ) -> Option<Notification>
    where
        E: cordis_rs::Event<Output = ()>,
    {
        let scope = match store
            .session_directory(&session_id)
            .ok()
            .flatten()
            .or_else(|| {
                sessions
                    .get(&session_id)
                    .map(|session| session.cwd.to_string_lossy().into_owned())
            }) {
            Some(directory) => NotificationScope::Session {
                session_id,
                directory: Some(directory),
            },
            None => NotificationScope::Global,
        };
        Some(Notification {
            event_type,
            scope,
            parent_session_id,
            payload,
        })
    }
    let started = {
        let store = store.clone();
        let sessions = Arc::clone(&sessions);
        EventMapping::<TaskStarted>::new("task_started", None, move |properties| {
            notification::<TaskStarted>(
                "task.started",
                &store,
                &sessions,
                properties.session_id.clone(),
                None,
                serde_json::to_value(properties).ok()?,
            )
        })
        .into()
    };
    let progress = {
        let store = store.clone();
        let sessions = Arc::clone(&sessions);
        EventMapping::<TaskProgress>::new("task_progress", None, move |properties| {
            notification::<TaskProgress>(
                "task.progress",
                &store,
                &sessions,
                properties.session_id.clone(),
                None,
                serde_json::to_value(properties).ok()?,
            )
        })
        .into()
    };
    let completed = {
        let store = store.clone();
        let sessions = Arc::clone(&sessions);
        EventMapping::<TaskNotification>::new("task_notification", None, move |properties| {
            notification::<TaskNotification>(
                "task.notification",
                &store,
                &sessions,
                properties.session_id.clone(),
                None,
                serde_json::to_value(properties).ok()?,
            )
        })
        .into()
    };
    let idle = {
        let store = store.clone();
        let sessions = Arc::clone(&sessions);
        EventMapping::<TaskSubagentIdle>::new("task_subagent_idle", None, move |properties| {
            notification::<TaskSubagentIdle>(
                "task.subagent_idle",
                &store,
                &sessions,
                properties.session_id.clone(),
                properties.parent_session_id.clone(),
                serde_json::to_value(properties).ok()?,
            )
        })
        .into()
    };
    vec![started, progress, completed, idle]
}

/// 问答通知映射：`question.asked` / `question.replied` / `question.rejected` 按
/// 会话路由，客户端据此在会话切换时重新渲染问答卡片。
///
/// 与权限审批一致，问答状态只存在于进程内的挂起表，事件直接来自工具插件，
/// 不经过会话存储，因此这里不需要读库，只用会话目录决定通知范围。
fn question_event_mappings(store: Arc<SqliteStore>) -> Vec<ErasedMapping> {
    use codeagent_plugin_tool_ask_user::{QuestionAsked, QuestionRejected, QuestionReplied};
    fn notification<E>(
        event_type: &'static str,
        store: &SqliteStore,
        session_id: String,
        payload: serde_json::Value,
    ) -> Option<Notification>
    where
        E: cordis_rs::Event<Output = ()>,
    {
        let scope = match store.session_directory(&session_id) {
            Ok(Some(directory)) => NotificationScope::Session {
                session_id,
                directory: Some(directory),
            },
            _ => NotificationScope::Global,
        };
        Some(Notification {
            event_type,
            scope,
            parent_session_id: None,
            payload,
        })
    }
    let asked = {
        let store = store.clone();
        EventMapping::<QuestionAsked>::new("question_asked", None, move |properties| {
            notification::<QuestionAsked>(
                "question.asked",
                &store,
                properties.session_id.clone(),
                serde_json::to_value(properties).ok()?,
            )
        })
        .into()
    };
    let replied = {
        let store = store.clone();
        EventMapping::<QuestionReplied>::new("question_replied", None, move |properties| {
            notification::<QuestionReplied>(
                "question.replied",
                &store,
                properties.session_id.clone(),
                serde_json::to_value(properties).ok()?,
            )
        })
        .into()
    };
    let rejected = {
        let store = store.clone();
        EventMapping::<QuestionRejected>::new("question_rejected", None, move |properties| {
            notification::<QuestionRejected>(
                "question.rejected",
                &store,
                properties.session_id.clone(),
                serde_json::to_value(properties).ok()?,
            )
        })
        .into()
    };
    vec![asked, replied, rejected]
}

/// 运行态通知（`session.state_changed`/`session.status`）的最小发射间隔。
///
/// 通知只表达“当前状态”，窗口内丢弃中间态、窗口末补发最新一条是安全的；终态事件
/// （`session.idle`/`session.completed`/`session.error`）不节流。
const SESSION_STATUS_INTERVAL: Duration = Duration::from_millis(100);

/// 只登记到会话服务的会话：组合根没有从存储层得到的登记数据。
///
/// 会话插件在会话登记和恢复时发布的事件带会话的工作目录和创建时刻，记在这里，供这个会话
/// 之后的消息、标题变更、关闭和删除事件使用。
#[derive(Default)]
struct ServiceSessions(Mutex<HashMap<String, ServiceSession>>);

/// 关闭后保留会话路由信息的时长。
///
/// 删除请求在同一个调用里先关闭会话、再移除数据、最后发布 `session/next/deleted`，所以关闭后不
/// 立即丢弃路由，删除通知还要用它。超过窗口的关闭会话在下一次登记或关闭时清理，避免长时间
/// 运行后无限积累。
const CLOSED_SESSION_RETENTION: Duration = Duration::from_secs(60);

#[derive(Clone, Default)]
struct ServiceSession {
    cwd: PathBuf,
    /// 创建时刻，Unix 毫秒。
    created_at: f64,
    /// 关闭时刻；`None` 表示会话仍打开。关闭后不立即丢弃：删除通知还要用这条路由。
    closed_at: Option<Instant>,
    /// 该会话最近一条用户消息的 ID；之后的助手消息以它为父消息。
    last_user_message_id: Option<String>,
    /// 助手消息里每个工具调用的 ID 到所属消息 ID 的映射，供权限请求补全 tool.messageID。
    tool_call_messages: HashMap<String, String>,
}

impl ServiceSession {
    fn expired(&self) -> bool {
        self.closed_at
            .is_some_and(|closed_at| closed_at.elapsed() >= CLOSED_SESSION_RETENTION)
    }
}

impl ServiceSessions {
    fn get(&self, session_id: &str) -> Option<ServiceSession> {
        self.with(|sessions| {
            sessions.retain(|_, session| !session.expired());
            sessions.get(session_id).cloned()
        })
    }

    fn insert(&self, session_id: &str, session: ServiceSession) {
        self.with(|sessions| {
            sessions.retain(|_, session| !session.expired());
            sessions.insert(session_id.to_owned(), session);
        });
    }

    /// 会话关闭：保留它的路由，直到删除通知用完或过了保留窗口。
    fn close(&self, session_id: &str) {
        self.with(|sessions| {
            sessions.retain(|_, session| !session.expired());
            if let Some(session) = sessions.get_mut(session_id) {
                session.closed_at = Some(Instant::now());
            }
        });
    }

    fn remove(&self, session_id: &str) {
        self.with(|sessions| {
            sessions.remove(session_id);
        });
    }

    /// 记录一条用户消息：该会话之后的助手消息以它为父消息。
    fn note_user_message(&self, session_id: &str, message_id: &str) {
        self.with(|sessions| {
            if let Some(session) = sessions.get_mut(session_id) {
                session.last_user_message_id = Some(message_id.to_owned());
            }
        });
    }

    /// 该会话最近一条用户消息的 ID，作为助手消息的父消息。
    fn parent_for_assistant(&self, session_id: &str) -> Option<String> {
        self.get(session_id)?.last_user_message_id
    }

    /// 记录助手消息里每个工具调用所属的消息。
    fn note_tool_calls(&self, session_id: &str, message: &Message) {
        let calls: Vec<(String, String)> = message
            .content
            .iter()
            .filter_map(|block| match block {
                MessageBlock::ToolUse { id, .. } => Some((id.0.clone(), message.id.0.clone())),
                _ => None,
            })
            .collect();
        if calls.is_empty() {
            return;
        }
        self.with(|sessions| {
            if let Some(session) = sessions.get_mut(session_id) {
                session.tool_call_messages.extend(calls);
            }
        });
    }

    /// 发起指定工具调用的助手消息 ID。
    fn message_for_tool_call(&self, session_id: &str, call_id: &str) -> Option<String> {
        self.get(session_id)?
            .tool_call_messages
            .get(call_id)
            .cloned()
    }

    fn with<R>(&self, update: impl FnOnce(&mut HashMap<String, ServiceSession>) -> R) -> R {
        update(
            &mut *self
                .0
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()),
        )
    }
}

/// 上下文插件与 Agent 运行时在 Cordis 事件总线上发布的会话与消息领域事件：翻译为客户端
/// 通知，载荷按 `core-wire` 为对应事件定义的结构组装（见 [`super::context_events`]）。
///
/// 这些事件只属于一个会话，不进入全局事件流。`session.created` 只在会话插件创建会话时产生，
/// 标题取创建请求里的 `title`。恢复已有会话不产生通知，只记下它的工作目录和创建时刻，供它
/// 之后的标题变更、消息和关闭事件路由。
///
/// 会话关闭（`session/next/closed`）映射为对外 `session.deleted`：关闭后会话不再可用，沿用
/// 它兼容既有客户端。会话删除（`session/next/deleted`）映射为 `session.next.deleted`。
/// 两者都只带会话 ID：删除生效后不再有会话信息可回读，这与删除事务产生的最小删除通知一致。
fn context_event_mappings(
    store: Arc<SqliteStore>,
    service_sessions: Arc<ServiceSessions>,
) -> Vec<ErasedMapping> {
    use super::context_events::{self, DEFAULT_TITLE, SessionFacts, now_ms};
    use super::runtime_events;
    use agent_runtime_contracts::services::execution_and_scheduling::events as ev;
    use codeagent_plugin_session_controller::SessionStatusEvent;
    use context_management_contracts::context::context_usage::{ContextUsage, ContextUsageEvent};
    use context_management_contracts::session::service::session_meta::SessionMetaUpdatedEvent;
    use context_management_contracts::session::service::session_revert::events::MessageRemovedEvent;
    use context_management_contracts::session::service::{
        MessageCreatedEvent, SessionClosedEvent, SessionCreatedEvent, SessionDeletedEvent,
        SessionStateRestoredEvent,
    };
    use context_management_contracts::session::session_meta::MetaChangedEntry;
    use context_management_contracts::session_management::compact::{
        CompactBoundary, CompactTrigger, CompactionDelta, CompactionEnded, CompactionStarted,
        SessionCompacted,
    };
    use context_management_contracts::session_management::service::compact::{
        CompactBoundaryEvent, CompactionDeltaEvent, CompactionEndedEvent, CompactionStartedEvent,
        SessionCompactedEvent,
    };

    /// 事件的目录。存储层登记的会话用登记的目录；其余会话属于本机使用者，目录取自会话插件
    /// 在它创建或恢复会话时发布的事件。两处都没有记录时返回 `None`，这一条事件被丢弃
    /// （总线计入 `filtered`），事件流本身不受影响。
    fn directory(
        store: &SqliteStore,
        sessions: &ServiceSessions,
        session_id: &str,
    ) -> Option<String> {
        if let Some(directory) = store.session_directory(session_id).ok().flatten() {
            return Some(directory);
        }
        let session = sessions.get(session_id)?;
        Some(session.cwd.to_string_lossy().into_owned())
    }

    /// 组装会话信息所需的登记数据：会话插件在创建或恢复会话时给出的目录和创建时刻。更新时刻
    /// 取当前时刻：通知总在变更之后发出。
    fn facts(sessions: &ServiceSessions, session_id: &str) -> Option<SessionFacts> {
        sessions.get(session_id).map(|session| SessionFacts {
            directory: session.cwd.to_string_lossy().into_owned(),
            created_at: session.created_at,
            updated_at: now_ms(),
        })
    }

    /// 只带会话 ID 的会话通知。
    fn identified(
        store: &SqliteStore,
        sessions: &ServiceSessions,
        event_type: &'static str,
        session_id: &str,
    ) -> Option<Notification> {
        Some(Notification {
            event_type,
            scope: NotificationScope::Session {
                session_id: session_id.to_owned(),
                directory: Some(directory(store, sessions, session_id)?),
            },
            parent_session_id: None,
            payload: serde_json::json!({ "sessionID": session_id }),
        })
    }

    /// 带会话信息的会话通知：`session.created` 与 `session.updated`。`title` 是事件的发布方
    /// 解析好的显示标题；`changed` 是本次提交的元数据变更（`session.created` 传空切片）。
    fn with_session_info(
        store: &SqliteStore,
        sessions: &ServiceSessions,
        event_type: &'static str,
        session_id: &str,
        title: &str,
        changed: &[MetaChangedEntry],
    ) -> Option<Notification> {
        let notification = identified(store, sessions, event_type, session_id)?;
        let facts = facts(sessions, session_id)?;
        Some(Notification {
            payload: serde_json::json!({
                "sessionID": session_id,
                "info": context_events::session_info(session_id, &facts, title, changed),
            }),
            ..notification
        })
    }

    /// 消息正文通知：`message.updated`，`info` 里带这条消息的完整内容。发布方拿不到消息内容，
    /// 或者消息是 system 角色时没有通知。
    fn with_message_body(
        store: &SqliteStore,
        sessions: &ServiceSessions,
        event_type: &'static str,
        session_id: &str,
        message: &Message,
    ) -> Option<Notification> {
        let mut notification = identified(store, sessions, event_type, session_id)?;
        notification.payload["info"] = context_events::message_body_info(message)?;
        Some(notification)
    }

    /// 消息通知：带会话 ID 和 `core-wire` 定义的消息结构。`core-wire` 的 `message.created` 与
    /// `message.removed` 都是这两个字段，`message.removed` 另带 `messageID`，由调用方补上。
    /// 发布方拿不到消息内容（`message` 为 `None`）或者消息是 system 角色时没有 `info`。
    fn with_message_info(
        store: &SqliteStore,
        sessions: &ServiceSessions,
        event_type: &'static str,
        session_id: &str,
        message: Option<&Message>,
        parent_id: Option<&str>,
    ) -> Option<Notification> {
        let notification = identified(store, sessions, event_type, session_id)?;
        let mut payload = serde_json::json!({ "sessionID": session_id });
        if let Some(message) = message {
            // system/tool 没有可表达的消息头；删除通知仍应保留 sessionID/messageID，
            // 不能因为可选的 info 转换失败而丢掉整条通知。
            if let Some(info) = context_events::message_info(message, session_id, parent_id) {
                payload["info"] = info;
            } else if event_type == "message.created" {
                return None;
            }
        }
        Some(Notification {
            payload,
            ..notification
        })
    }

    /// 运行时的会话事件 → 通知：事件只带会话 ID，目录由 [`directory`] 从登记或会话插件发布的
    /// 创建/恢复事件补齐；两处都没有记录时丢弃这一条。
    fn runtime_notice(
        store: &SqliteStore,
        sessions: &ServiceSessions,
        event_type: &'static str,
        session_id: &str,
        payload: serde_json::Value,
    ) -> Option<Notification> {
        Some(Notification {
            event_type,
            scope: NotificationScope::Session {
                session_id: session_id.to_owned(),
                directory: Some(directory(store, sessions, session_id)?),
            },
            parent_session_id: None,
            payload,
        })
    }

    let created = {
        let store = store.clone();
        let sessions = Arc::clone(&service_sessions);
        EventMapping::<SessionCreatedEvent>::new("session_created", None, move |payload| {
            sessions.insert(
                payload.session_id.as_str(),
                ServiceSession {
                    cwd: payload.cwd.clone(),
                    created_at: now_ms(),
                    closed_at: None,
                    ..Default::default()
                },
            );
            // 标题取创建请求里的 `title`，没有给出时用默认标题；随后的标题变更由
            // `session.updated` 通知。
            let title = requested_title(&payload.params);
            with_session_info(
                &store,
                &sessions,
                "session.created",
                payload.session_id.as_str(),
                title.as_deref().unwrap_or(DEFAULT_TITLE),
                &[],
            )
        })
        .into()
    };
    let restored = {
        let sessions = Arc::clone(&service_sessions);
        EventMapping::<SessionStateRestoredEvent>::new(
            "session_state_restored",
            None,
            move |payload| {
                // 恢复已有会话不是新建，不产生对外通知；记下它的工作目录和创建时刻。
                // 新登记的时刻：转录没有可靠的创建时间时取当前时刻。
                let created_at = payload
                    .created_at
                    .filter(|created_at| *created_at > 0)
                    .map(|created_at| created_at as f64)
                    .unwrap_or_else(now_ms);
                sessions.insert(
                    payload.session_id.as_str(),
                    ServiceSession {
                        cwd: payload.cwd.clone(),
                        created_at,
                        closed_at: None,
                        ..Default::default()
                    },
                );
                None
            },
        )
        .into()
    };
    let closed = {
        let store = store.clone();
        let sessions = Arc::clone(&service_sessions);
        EventMapping::<SessionClosedEvent>::new("session_closed", None, move |payload| {
            let notification = identified(
                &store,
                &sessions,
                // 关闭后会话不再可用：对外沿用 `session.deleted`，兼容既有客户端。
                "session.deleted",
                payload.session_id.as_str(),
            );
            // 不立即丢弃路由：同一个删除调用紧接着发布 `session/next/deleted`，还要用这条登记。
            sessions.close(payload.session_id.as_str());
            notification
        })
        .into()
    };
    let deleted = {
        let store = store.clone();
        let sessions = Arc::clone(&service_sessions);
        EventMapping::<SessionDeletedEvent>::new("session_deleted", None, move |payload| {
            // 删除已生效，之后不会再有这个会话的事件：通知先取路由，再丢弃登记。
            let notification = identified(
                &store,
                &sessions,
                "session.next.deleted",
                payload.session_id.as_str(),
            );
            sessions.remove(payload.session_id.as_str());
            notification
        })
        .into()
    };
    // 追加成功发 `message.created`：消息内容由随后的 `message.part.*` 事件携带。
    let message_created = {
        let store = store.clone();
        let sessions = Arc::clone(&service_sessions);
        EventMapping::<MessageCreatedEvent>::new("message_created", None, move |payload| {
            let session_id = payload.session_id.as_str();
            let message = &payload.message;
            // 客户端按 parentID 把助手消息归到一轮：父消息是该会话最近一条用户消息。
            // 工具结果和用户输入一样，是模型下一条回复所回复的消息。
            if matches!(message.role, MessageRole::User | MessageRole::Tool) {
                sessions.note_user_message(session_id, &message.id.0);
            }
            let parent_id = (message.role == MessageRole::Assistant)
                .then(|| sessions.parent_for_assistant(session_id))
                .flatten();
            sessions.note_tool_calls(session_id, message);
            with_message_info(
                &store,
                &sessions,
                "message.created",
                session_id,
                Some(message),
                parent_id.as_deref(),
            )
        })
        .into()
    };
    // 模型回复开始（Agent 运行时发布）：`message.created` 先认定这一轮的助手消息；正文随后由
    // 内容块事件和会话写入产生的 `message.updated` 带出。自动重试的每次尝试有自己的消息标识，
    // 各发一条。路由不到目录的事件照 [`runtime_notice`] 的约定丢弃。
    let reply_started = {
        let store = store.clone();
        let sessions = Arc::clone(&service_sessions);
        EventMapping::<ev::LlmReplyStartedEvent>::new("llm_reply_started", None, move |payload| {
            let payload = &payload.properties;
            let session_id = payload.session_id.to_string();
            let parent_id = sessions.parent_for_assistant(session_id.as_str());
            let mut notification =
                identified(&store, &sessions, "message.created", session_id.as_str())?;
            notification.payload["info"] =
                runtime_events::reply_started_info(&payload, parent_id.as_deref());
            Some(notification)
        })
        .into()
    };
    // 回复被放弃或失败：这条尝试对外认定过，按它认定时的消息标识发 `message.updated`，
    // `finish` 为失败并带原因，客户端据此结束这条助手消息。成功结束时没有这条通知。
    // 认定归属之后紧接着补一条带正文的 `message.updated`：运行时的内容块事件先于助手消息到达，
    // 客户端在认定回复之前收到的内容块不会显示。
    let reply_completed = {
        let store = store.clone();
        let sessions = Arc::clone(&service_sessions);
        EventMapping::<ev::LlmReplyCompletedEvent>::new(
            "llm_reply_completed",
            None,
            move |payload| {
                let payload = &payload.properties;
                let session_id = payload.session_id.to_string();
                let parent_id = sessions.parent_for_assistant(session_id.as_str());
                let info = runtime_events::reply_failed_info(&payload, parent_id.as_deref())?;
                let mut notification =
                    identified(&store, &sessions, "message.updated", session_id.as_str())?;
                notification.payload["info"] = info;
                Some(notification)
            },
        )
        .into()
    };
    let message_updated = {
        let store = store.clone();
        let sessions = Arc::clone(&service_sessions);
        EventMapping::<MessageCreatedEvent>::new("message_body_updated", None, move |payload| {
            with_message_body(
                &store,
                &sessions,
                "message.updated",
                payload.session_id.as_str(),
                &payload.message,
            )
        })
        .into()
    };
    let message_removed = {
        let store = store.clone();
        let sessions = Arc::clone(&service_sessions);
        EventMapping::<MessageRemovedEvent>::new("message_removed", None, move |payload| {
            let message = payload.info.as_ref().map(|info| &info.message);
            let mut notification = with_message_info(
                &store,
                &sessions,
                "message.removed",
                payload.session_id.as_str(),
                message,
                None,
            )?;
            notification.payload["messageID"] = serde_json::json!(payload.message_id.0.as_str());
            Some(notification)
        })
        .into()
    };
    let meta_updated = {
        let store = store.clone();
        let sessions = Arc::clone(&service_sessions);
        EventMapping::<SessionMetaUpdatedEvent>::new(
            "session_meta_updated",
            // 每次写入各发一条：通知带的是本次变更，合并会丢掉中间那次写入的键。
            None,
            move |payload| {
                with_session_info(
                    &store,
                    &sessions,
                    "session.updated",
                    payload.session_id.as_str(),
                    &payload.title,
                    &payload.changed_entries,
                )
            },
        )
        .into()
    };
    // 模型回复内容块事件（Agent 运行时发布）：`message.part.updated` 带内容块的完整快照，
    // `message.part.delta` 带文本增量。不设节流——中间增量不能合并；总线恒瞬态，事件随
    // 广播分发、实例级流按 directory 过滤，消费落后由收端的 `server.stream_reset` 触发
    // 快照对齐。路由不到目录的事件照 [`runtime_notice`] 的约定丢弃。
    let block_received = {
        let store = store.clone();
        let sessions = Arc::clone(&service_sessions);
        EventMapping::<ev::LlmBlockReceivedEvent>::new("llm_block_received", None, move |payload| {
            let payload = &payload.properties;
            runtime_notice(
                &store,
                &sessions,
                "message.part.updated",
                payload.session_id.as_str(),
                serde_json::to_value(runtime_events::part_updated(&payload)?).ok()?,
            )
        })
        .into()
    };
    let chunk_received = {
        let store = store.clone();
        let sessions = Arc::clone(&service_sessions);
        EventMapping::<ev::LlmChunkReceivedEvent>::new("llm_chunk_received", None, move |payload| {
            let payload = &payload.properties;
            runtime_notice(
                &store,
                &sessions,
                "message.part.delta",
                payload.session_id.as_str(),
                serde_json::to_value(runtime_events::part_delta(&payload)).ok()?,
            )
        })
        .into()
    };
    // 工具调用结束后更新工具内容块的状态；被跳过和结果未知时转换函数返回空，不发布。
    let tool_call_completed = {
        let store = store.clone();
        let sessions = Arc::clone(&service_sessions);
        EventMapping::<ev::ToolCallCompletedEvent>::new(
            "tool_call_completed",
            None,
            move |payload| {
                let payload = &payload.properties;
                runtime_notice(
                    &store,
                    &sessions,
                    "message.part.updated",
                    payload.session_id.as_str(),
                    serde_json::to_value(runtime_events::tool_call_part_updated(&payload)?).ok()?,
                )
            },
        )
        .into()
    };
    // 运行时与会话控制器的会话生命周期事件。它们不进入全局事件流：只属于一个会话，
    // 路由字段由 `routing` 补齐。`session.status` 是会话控制器对 `agent-runtime/agent.status_changed`
    // 和 `agent-runtime/agent.created` 的对外投影；它与 `session.state_changed` 两者都发，
    // 客户端按需消费其一即可。
    let state_changed = {
        let store = store.clone();
        let sessions = Arc::clone(&service_sessions);
        EventMapping::<ev::AgentStatusChangedEvent>::new(
            "agent_status_changed",
            Some(SESSION_STATUS_INTERVAL),
            move |payload| {
                let payload = &payload.properties;
                runtime_notice(
                    &store,
                    &sessions,
                    "session.state_changed",
                    payload.identity.session_id.as_str(),
                    serde_json::to_value(runtime_events::session_state_changed(&payload)).ok()?,
                )
            },
        )
        .into()
    };
    // 状态变为空闲时追加 `session.idle`；它不节流，所以单独注册一条映射。
    let idle = {
        let store = store.clone();
        let sessions = Arc::clone(&service_sessions);
        EventMapping::<ev::AgentStatusChangedEvent>::new(
            "agent_status_idle",
            None,
            move |payload| {
                let payload = &payload.properties;
                let properties = runtime_events::session_idle(&payload)?;
                let session_id = properties.session_id.clone();
                runtime_notice(
                    &store,
                    &sessions,
                    "session.idle",
                    session_id.as_str(),
                    serde_json::to_value(properties).ok()?,
                )
            },
        )
        .into()
    };
    let completed = {
        let store = store.clone();
        let sessions = Arc::clone(&service_sessions);
        EventMapping::<ev::AgentCompletedEvent>::new("agent_completed", None, move |payload| {
            let payload = &payload.properties;
            let session_id = payload.identity.session_id.to_string();
            runtime_notice(
                &store,
                &sessions,
                "session.completed",
                session_id.as_str(),
                serde_json::to_value(runtime_events::session_completed(&payload)).ok()?,
            )
        })
        .into()
    };
    // 有错误信息才发 `session.error`，同样单独注册一条映射。
    let failed = {
        let store = store.clone();
        let sessions = Arc::clone(&service_sessions);
        EventMapping::<ev::AgentCompletedEvent>::new(
            "agent_completed_error",
            None,
            move |payload| {
                let payload = &payload.properties;
                let properties = runtime_events::session_error(&payload)?;
                let session_id = properties.session_id.clone()?;
                runtime_notice(
                    &store,
                    &sessions,
                    "session.error",
                    session_id.as_str(),
                    serde_json::to_value(properties).ok()?,
                )
            },
        )
        .into()
    };
    let status = {
        let store = store.clone();
        let sessions = Arc::clone(&service_sessions);
        EventMapping::<SessionStatusEvent>::new(
            "session_status",
            Some(SESSION_STATUS_INTERVAL),
            move |payload| {
                runtime_notice(
                    &store,
                    &sessions,
                    "session.status",
                    payload.properties.session_id.as_str(),
                    serde_json::to_value(&payload.properties).ok()?,
                )
            },
        )
        .into()
    };
    // 上下文用量：`context/usage` 只在轮次结束时发布，不设节流；按 core-wire 的
    // `session.updated` 通知发出，`info` 只带会话 ID 与 `tokens`。
    let context_usage = {
        let store = store.clone();
        let sessions = Arc::clone(&service_sessions);
        EventMapping::<ContextUsageEvent>::new(
            "context_usage",
            None,
            move |payload: &ContextUsage| {
                // `SessionTokens` 没有独立的估算字段：缓存合并值放在 `read`，估算总量放在
                // `contextWindow`。
                Some(Notification {
                    event_type: "session.updated",
                    scope: NotificationScope::Session {
                        session_id: payload.session_id.as_str().to_owned(),
                        directory: Some(directory(&store, &sessions, payload.session_id.as_str())?),
                    },
                    parent_session_id: None,
                    payload: serde_json::json!({
                        "sessionID": payload.session_id.as_str(),
                        "info": {
                            "id": payload.session_id.as_str(),
                            "tokens": {
                                "input": payload.input_usage as f64,
                                "output": payload.output_usage as f64,
                                "cache": { "read": payload.cache_usage as f64 },
                                "contextWindow": payload.estimate_total_usage as f64,
                            },
                        },
                    }),
                })
            },
        )
        .into()
    };
    let compaction_started = {
        let store = store.clone();
        let sessions = Arc::clone(&service_sessions);
        EventMapping::<CompactionStartedEvent>::new(
            "compaction_started",
            None,
            move |payload: &CompactionStarted| {
                Some(Notification {
                    event_type: "session.next.compaction.started",
                    scope: NotificationScope::Session {
                        session_id: payload.session_id.as_str().to_owned(),
                        directory: Some(directory(&store, &sessions, payload.session_id.as_str())?),
                    },
                    parent_session_id: None,
                    payload: serde_json::json!({
                        "timestamp": now_ms(),
                        "sessionID": payload.session_id.as_str(),
                        "messageID": format!("compact-summary-{}", payload.operation_id),
                        "reason": match payload.trigger {
                            CompactTrigger::Manual => "manual",
                            CompactTrigger::Auto | CompactTrigger::Reactive => "auto",
                        },
                    }),
                })
            },
        )
        .into()
    };
    let compaction_delta = {
        let store = store.clone();
        let sessions = Arc::clone(&service_sessions);
        EventMapping::<CompactionDeltaEvent>::new(
            "compaction_delta",
            None,
            move |payload: &CompactionDelta| {
                Some(Notification {
                    event_type: "session.next.compaction.delta",
                    scope: NotificationScope::Session {
                        session_id: payload.session_id.as_str().to_owned(),
                        directory: Some(directory(&store, &sessions, payload.session_id.as_str())?),
                    },
                    parent_session_id: None,
                    payload: serde_json::json!({
                        "timestamp": now_ms(),
                        "sessionID": payload.session_id.as_str(),
                        "messageID": format!("compact-summary-{}", payload.operation_id),
                        "text": payload.text,
                    }),
                })
            },
        )
        .into()
    };
    let compaction_ended = {
        let store = store.clone();
        let sessions = Arc::clone(&service_sessions);
        EventMapping::<CompactionEndedEvent>::new(
            "compaction_ended",
            None,
            move |payload: &CompactionEnded| {
                let mut properties = serde_json::json!({
                    "timestamp": now_ms(),
                    "sessionID": payload.session_id.as_str(),
                    "messageID": format!("compact-summary-{}", payload.operation_id),
                    // wire 的 reason 只有 auto / manual，按触发来源区分；
                    // 失败与中止的明细走可选的 `error`。
                    "reason": match payload.trigger {
                        CompactTrigger::Manual => "manual",
                        CompactTrigger::Auto | CompactTrigger::Reactive => "auto",
                    },
                    "text": payload.summary_text.as_deref().unwrap_or_default(),
                    "recent": payload.recent.as_deref().unwrap_or_default(),
                });
                if let Some(pre_tokens) = payload.pre_tokens {
                    properties["preTokens"] = serde_json::json!(pre_tokens as f64);
                }
                if let Some(post_tokens) = payload.post_tokens {
                    properties["postTokens"] = serde_json::json!(post_tokens as f64);
                }
                if let Some(summary_text) = &payload.summary_text {
                    properties["summaryText"] = serde_json::json!(summary_text);
                }
                if let Some(error) = &payload.error {
                    properties["error"] = serde_json::json!(error);
                }
                Some(Notification {
                    event_type: "session.next.compaction.ended",
                    scope: NotificationScope::Session {
                        session_id: payload.session_id.as_str().to_owned(),
                        directory: Some(directory(&store, &sessions, payload.session_id.as_str())?),
                    },
                    parent_session_id: None,
                    payload: properties,
                })
            },
        )
        .into()
    };
    let session_compacted = {
        let store = store.clone();
        let sessions = Arc::clone(&service_sessions);
        EventMapping::<SessionCompactedEvent>::new(
            "session_compacted",
            None,
            move |payload: &SessionCompacted| {
                Some(Notification {
                    event_type: "session.compacted",
                    scope: NotificationScope::Session {
                        session_id: payload.session_id.as_str().to_owned(),
                        directory: Some(directory(&store, &sessions, payload.session_id.as_str())?),
                    },
                    parent_session_id: None,
                    payload: serde_json::json!({
                        // core-wire 的 `session.compacted` 只认这些字段（deny_unknown_fields）；
                        // 其余统计项都是可选的，没有就不写。
                        "sessionID": payload.session_id.as_str(),
                        "trigger": match payload.trigger {
                            CompactTrigger::Manual => "manual",
                            CompactTrigger::Auto | CompactTrigger::Reactive => "auto",
                        },
                    }),
                })
            },
        )
        .into()
    };
    let compact_boundary = {
        let store = store.clone();
        let sessions = Arc::clone(&service_sessions);
        EventMapping::<CompactBoundaryEvent>::new(
            "compact_boundary",
            None,
            move |payload: &CompactBoundary| {
                Some(Notification {
                    event_type: "compact_boundary",
                    scope: NotificationScope::Session {
                        session_id: payload.session_id.as_str().to_owned(),
                        directory: Some(directory(&store, &sessions, payload.session_id.as_str())?),
                    },
                    parent_session_id: None,
                    payload: serde_json::json!({
                        // `compact_boundary` 不在 core-wire 契约里，按固定格式发：
                        // {sessionID, trigger, preTokens, messageSummarized, preservedSegment}
                        "sessionID": payload.session_id.as_str(),
                        "trigger": match payload.trigger {
                            CompactTrigger::Manual => "manual",
                            CompactTrigger::Auto | CompactTrigger::Reactive => "auto",
                        },
                        "preTokens": payload.pre_tokens,
                        "messageSummarized": payload.messages_summarized,
                        "preservedSegment": payload.preserved_segment,
                    }),
                })
            },
        )
        .into()
    };
    vec![
        created,
        restored,
        closed,
        deleted,
        reply_started,
        reply_completed,
        message_created,
        message_updated,
        message_removed,
        meta_updated,
        block_received,
        chunk_received,
        tool_call_completed,
        state_changed,
        idle,
        completed,
        failed,
        status,
        context_usage,
        compaction_started,
        compaction_delta,
        compaction_ended,
        session_compacted,
        compact_boundary,
    ]
}

/// 会话事实 → 通知。事实的载荷原样作为通知的载荷。
fn project_session_fact(event: &SessionFactEvent) -> Option<Notification> {
    let fact = &event.fact;
    Some(Notification {
        event_type: session_fact_event_type(&fact.fact),
        scope: NotificationScope::Session {
            session_id: fact.session_id.clone(),
            directory: fact.directory.clone(),
        },
        parent_session_id: fact.parent_session_id.clone(),
        payload: fact.payload.clone(),
    })
}

/// 创建会话的请求里的 `title`：是非空字符串时有效。
fn requested_title(
    params: &std::collections::BTreeMap<String, serde_json::Value>,
) -> Option<String> {
    match params.get("title") {
        Some(serde_json::Value::String(title)) if !title.trim().is_empty() => Some(title.clone()),
        _ => None,
    }
}

#[cfg(test)]
#[path = "../../tests/unit/service/startup/tests.rs"]
mod tests;
