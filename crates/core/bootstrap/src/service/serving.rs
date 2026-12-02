use super::{
    credential_jobs::CredentialJobsExt,
    desktop_delivery::DesktopDeliveryExt,
    plugin_supervision::{WasiHealthConfigExt, WorkerSupervisionConfigExt},
};
// 在已装配的服务上启动调度、回环 HTTP 和后台任务，并协调停机。

use super::{
    LocalService, ReasonCode, ShutdownSignal, access, attachment_scheduler, audit_retention,
    backup_scheduler, backup_status, backup_timing, builtin_reattachment, credential_jobs,
    credential_jobs::{CredentialJobsPlugin, CredentialJobsService},
    credential_revocation, critical_services, desktop_delivery, diagnostics, edge_plugin,
    file_maintenance::{FileMaintenancePlugin, FileMaintenanceService},
    hot_profile, maintenance_credentials, maintenance_notice, manual_backup, manual_health,
    model_credentials, operator_maintenance, plugin_admin_runtime, plugin_emergency,
    plugin_supervision, report_status, runtime_maintenance,
    scheduler_plugin::{DrainError, LaunchScheduler, SchedulerPlugin, SchedulerService},
    scoped_operator_token, shutdown, snapshot_worker, stop_control, ui, wait_for_shutdown,
    worker_startup,
};
use crate::{ServerState, router_with_transport};
use axum::{Extension, middleware};
use codeagent_plugin_agent_runtime::agent_loop::{KernelModelProvider, KernelTextGateway};
use codeagent_plugin_cac_llm::{CacLlmPlugin, CatalogConfig, CatalogPlugin};
use codeagent_plugin_model_custom::{
    CustomModelConfig, CustomModelPlugin, CustomModelPluginConfig, CustomModels,
};
use codeagent_plugin_model_providers::HttpsModelGateway;
use codeagent_plugin_model_selection::{ModelSelectionPlugin, SelectionConfig};
use core_services::base::{LlmRuntime, ModelSelector};
use std::{
    future::Future,
    io,
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::{net::TcpListener, sync::watch};

/// 接纳新 Turn 时只使用仍在线的 Provider 身份，确保持久记录与执行代次一致。
pub(super) fn bind_static_provider_admission<P>(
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
    /// 运行已配置的模型目录，同一调度器按持久绑定选择每个 Turn 的 Provider。
    pub async fn serve_with_model_catalog<P, G>(
        mut self,
        config: CatalogConfig<P>,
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
        let catalog = match self
            .runtime
            .mount_service::<_, LlmRuntime>(CatalogPlugin::default(), config)
            .await
        {
            Ok(service) => service,
            Err(error) => {
                self.abort_startup(ReasonCode::RuntimeUnavailable).await;
                return Err(error);
            }
        };
        Box::pin(self.serve_with_registered_models(catalog, gateway, stop)).await
    }

    /// 装配 Custom 插件的网关和存储，挂载模型服务并启动调度。
    pub async fn serve_with_custom_models<G: KernelTextGateway + 'static>(
        mut self,
        config: CustomModelConfig,
        gateway: G,
        stop: impl Future<Output = ()> + Send + 'static,
    ) -> io::Result<()> {
        if self.maintenance {
            return self.serve(stop, None).await;
        }
        self.require_no_wasi_routes()?;
        let Some(store) = self.state.storage.clone() else {
            self.abort_startup(ReasonCode::RuntimeUnavailable).await;
            return Err(io::Error::other(
                "custom model discovery requires session storage",
            ));
        };
        let default_model = config.default_model().clone();
        let custom = match CustomModelPluginConfig::with_discovery(
            config,
            Arc::new(store),
            |base_url, bearer| Ok(Arc::new(HttpsModelGateway::new(base_url, bearer)?)),
        ) {
            Ok(custom) => custom,
            Err(error) => {
                self.abort_startup(ReasonCode::InvalidConfiguration).await;
                return Err(error);
            }
        };
        let catalog = match self
            .runtime
            .mount_service::<_, LlmRuntime>(CacLlmPlugin, default_model)
            .await
        {
            Ok(service) => service,
            Err(error) => {
                self.abort_startup(ReasonCode::RuntimeUnavailable).await;
                return Err(error);
            }
        };
        let models = match self
            .runtime
            .mount_service::<_, CustomModels>(CustomModelPlugin, custom)
            .await
        {
            Ok(models) => models,
            Err(error) => {
                self.abort_startup(ReasonCode::InvalidConfiguration).await;
                return Err(error);
            }
        };
        self.state.active_custom_models = Some(models);
        Box::pin(self.serve_with_registered_models(catalog, gateway, stop)).await
    }

    async fn serve_with_registered_models<G: KernelTextGateway + 'static>(
        mut self,
        catalog: Arc<LlmRuntime>,
        gateway: G,
        stop: impl Future<Output = ()> + Send + 'static,
    ) -> io::Result<()> {
        let Some(store) = self.state.storage.clone() else {
            self.abort_startup(ReasonCode::RuntimeUnavailable).await;
            return Err(io::Error::other("model selection requires session storage"));
        };
        let selector = match self
            .runtime
            .mount_service::<_, ModelSelector>(
                ModelSelectionPlugin,
                SelectionConfig::new(Arc::new(store), catalog.clone()),
            )
            .await
        {
            Ok(service) => service,
            Err(error) => {
                self.abort_startup(ReasonCode::RuntimeUnavailable).await;
                return Err(error);
            }
        };
        let gateway = self.bind_tool_gateway(gateway).await?;
        let settings = crate::scheduler::SchedulerSettings::from(&self.runtime_profile);
        let checkpoint_key = self.checkpoint_key.take();
        self.state.bind_model_catalog(catalog.clone());
        self.state.bind_model_selector(selector);
        self.serve(
            stop,
            Some(Box::new(move |state, signal| {
                Box::pin(crate::scheduler::run_model_catalog(
                    state,
                    catalog,
                    gateway,
                    settings,
                    checkpoint_key,
                    signal,
                ))
            })),
        )
        .await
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
            .mount_service::<_, codeagent_plugin_model_providers::ModelProviderService>(
                codeagent_plugin_model_access::ModelProviderPlugin::new(),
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
            codeagent_plugin_model_providers::ModelProviderService::is_active,
            gateway,
            stop,
        )
        .await
    }

    pub(super) async fn serve_with_model_inner<P, G>(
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

    pub(super) fn serve(
        self,
        stop: impl Future<Output = ()> + Send + 'static,
        start_scheduler: Option<LaunchScheduler>,
    ) -> futures_util::future::BoxFuture<'static, io::Result<()>> {
        // 服务循环持有路由、运行插件和排空句柄。堆上保存该状态，避免各模型入口
        // 将大型 future 按值嵌入多层启动分支并耗尽 Windows 主线程栈。
        Box::pin(self.serve_inner(stop, start_scheduler))
    }

    /// 按挂载、接纳、排空的顺序运行；任何写入任务均在释放实例租约前完成或停止接纳。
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
            state.phase
                != codeagent_plugin_session_management::storage::OperatorMaintenancePhase::Ready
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
        let primary_stop_on_drop = shutdown::StopOnDrop(stop_primary.clone());
        let release_available = self.release_query.is_some();
        if release_available {
            let restored = match self.pre_ready_status.take() {
                Some(previous) => self.status_file.restore(&previous),
                None => self.status_file.clear(),
            };
            if let Err(error) = restored {
                tracing::warn!(kind = ?error.kind(), "could not restore startup history before mounting update routes");
            }
        }
        let release_routes = match super::releases::routes(
            &mut self.runtime,
            self.release_query.take(),
            self.authenticated_user_profile.take(),
            shutdown.clone(),
        )
        .await
        {
            Ok(routes) => routes,
            Err(error) => {
                self.abort_startup(ReasonCode::RuntimeUnavailable).await;
                return Err(error);
            }
        };
        if release_available {
            report_status(&self.status_file, self.startup_reason);
        }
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
                        }
                        .into(),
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
                    .mount_service::<_, SchedulerService>(SchedulerPlugin::new(), (launch, budget))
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
        let operator_control = if operator_store.as_ref().zip(snapshots.as_ref()).is_some() {
            let control = self
                .runtime
                .mount_service::<_, operator_maintenance::Control>(
                    operator_maintenance::ControlPlugin,
                    operator_maintenance::ControlConfig {
                        store: operator_store.clone().unwrap(),
                        business: access.business_writes(),
                        background: background.clone(),
                        dispatch: maintenance_dispatch.filter(|_| scheduler.is_some()),
                        health: health_check.clone(),
                        data_dir: self.data_dir.clone(),
                        backup_status: self.backup_status.clone(),
                        startup_settlement: deferred_settlement,
                    }
                    .into(),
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
        // 在移动 ServerState 到路由前复核重挂接目标，失败时跳过业务接纳。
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
        let primitive = self
            .runtime
            .mount_service::<_, core_services::CorePrimitivesService>(
                codeagent_plugin_core_primitives::CorePrimitivesPlugin,
                agent_runtime_activity::DetachedWrites::default(),
            )
            .await?;
        self.runtime.bind_primitives(primitive);
        let debug_scope = self.runtime.health_observer();
        self.runtime
            .mount_service::<_, core_services::PluginFrameworkService>(
                codeagent_plugin_plugin_framework::PluginFrameworkPlugin,
                debug_scope,
            )
            .await?;
        self.runtime
            .mount_service::<_, core_services::DebugSessionsService>(
                codeagent_plugin_debug_sessions::DebugSessionsPlugin,
                (),
            )
            .await?;
        self.runtime
            .mount_service::<_, core_services::CliCommandsService>(
                codeagent_plugin_cli_integration::CliIntegrationPlugin,
                (),
            )
            .await?;
        // Axum 从外向内执行后挂载的中间件。观测包住访问检查，访问检查先于业务处理器。
        let mut app = router_with_transport(self.state, self.transport)
            .merge(local_routes)
            .merge(release_routes)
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
        if release_available {
            app = app.layer(Extension(super::releases::Available));
        }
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
            let stop_primary_on_shutdown = stop_primary.clone();
            edge.serve(listener, app, async move {
                serving_stop.await;
                stop_primary_on_shutdown.send_replace(true);
                // 等待已进入系统凭据库的发布。监听还未释放，旧实例不能覆盖新实例的地址凭据。
                if let Some(publisher) = emergency_credential_task
                    && publisher.await.is_err()
                {
                    tracing::warn!("plugin emergency credential publisher interrupted");
                }
            })
            .await
        };
        drop(primary_stop_on_drop);
        let _ = shutdown.send(true);
        stop_primary.send_replace(true);
        for result in futures_util::future::join_all(launcher_credential_tasks).await {
            if result.is_err() {
                tracing::warn!(target: "codeagent_observability", "launcher credential publisher interrupted");
            }
        }
        if let Some(health) = wasi_health
            && health.stop_and_join().await.is_err()
        {
            tracing::warn!(target: "codeagent_observability", "WASI health task failed while stopping");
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
            shutdown::finalize_storage(store, snapshots, self.instance_lock.clone(), final_backup)
                .await
        } else {
            Ok(())
        };
        let disposed = self.runtime.shutdown().await.map_err(io::Error::other);
        // 各清理阶段已经执行完毕。合并结果时保留先发生阶段的错误。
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
