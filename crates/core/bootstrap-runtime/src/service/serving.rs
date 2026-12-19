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
    scheduler_plugin::{
        DrainError, LaunchScheduler, SchedulerInput, SchedulerPlugin, SchedulerService,
    },
    scoped_operator_token, shutdown, snapshot_worker, stop_control, wait_for_shutdown,
    worker_startup,
};
use crate::mock_runtime::agent_loop::{KernelModelProvider, KernelTextGateway};
use crate::model_provider_http::ProviderManagement;
use crate::{ServerState, VerifiedWorkerProvider, router_with_transport};
use axum::Extension;
use codeagent_plugin_cac_llm::{
    CacLlmPlugin, CatalogConfig, CatalogPlugin, LlmRuntimePlugin, fixed_provider_catalog,
};
use codeagent_plugin_cac_llm::{HttpsCodecRegistry, HttpsModelGateway};
use codeagent_plugin_configuration_and_feature_flags::{
    ModelProviderSettings, UserGlobalSettings, settings::ProjectModelSettings,
};
use codeagent_plugin_model_custom::{
    CustomModelConfig, CustomModelPlugin, CustomModelPluginConfig, CustomModels,
    GatewayRequestOptions, ModelProtocol, RefreshMode, SettingsModelConnections,
    model_settings_document,
};
use codeagent_plugin_model_selection::{
    CatalogCaller, CatalogScopeError, CatalogTrigger, ModelSelectionPlugin, RefreshPublisher,
    SelectionConfig, TranscriptModelStore,
};
use configuration_and_feature_flags_contracts::settings::Document;
use context_management_contracts::session::service::{SessionMetaService, SessionService};
use core_contracts::ModelRef;
use core_runtime_services::llm::LlmRuntimeService;
use core_runtime_services::shutdown::LifecyclePhase;
use model_access_contracts::{ModelSelectionError, services::LlmRuntime};
use model_providers_contracts::model_defaults::SettingsModelGateway;
use model_selection_contracts::services::ModelSelector;
use std::{
    future::Future,
    io,
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::sync::watch;

use super::settings_model_credentials;

pub(crate) const SETTINGS_MODEL_CONNECTIONS: SettingsModelConnections = SettingsModelConnections {
    connect: connect_settings_gateway,
    decrypt: settings_model_credentials::decrypt,
    profile_available: settings_profile_available,
};

fn connect_settings_gateway(
    protocol: ModelProtocol<'_>,
    url: &str,
    key: &str,
    options: GatewayRequestOptions<'_>,
) -> io::Result<Arc<dyn SettingsModelGateway>> {
    Ok(Arc::new(HttpsModelGateway::from_settings(
        url,
        key,
        protocol.profile(),
        options.headers,
        options.temperature,
        options.top_p,
    )?))
}

fn settings_profile_available(profile: &str) -> bool {
    HttpsCodecRegistry::builtins().contains(profile)
}

fn user_model_settings(
    settings: &cordis_rs::ServiceRef<ModelProviderSettings>,
) -> io::Result<Option<Document>> {
    model_settings_document(
        settings
            .call(|s, _| s.user_snapshot())
            .map_err(io::Error::other)?,
    )
}

/// Publish a process-wide notification without retaining the host after shutdown.
fn catalog_publisher(state: &ServerState, event: &'static str) -> RefreshPublisher {
    let scopes = state.event_scopes().as_ref().map(Arc::downgrade);
    Arc::new(move || {
        let scopes = scopes.as_ref().and_then(std::sync::Weak::upgrade);
        Box::pin(async move {
            if let Some(scopes) = scopes
                && let Err(error) =
                    super::process_events::publish(&scopes, event, serde_json::json!({})).await
            {
                tracing::warn!(
                    target: super::process_events::LOG_TARGET,
                    event, error = ?error,
                    "model catalog notification failed"
                );
            }
        })
    })
}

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

struct MaintenanceStartup {
    operator_store: Option<super::SqliteStore>,
    paused_on_start: bool,
    deferred_settlement: Option<super::startup_resources::StartupSettlement>,
    maintenance_dispatch: Option<crate::scheduler::MaintenanceDispatch>,
    startup_drain: Option<tokio::sync::oneshot::Receiver<io::Result<()>>>,
}

struct ServingServices {
    storage_watch: Option<Arc<runtime_maintenance::PrimaryWatchService>>,
    desktop_delivery: Option<Arc<desktop_delivery::DesktopDeliveryService>>,
    credential_jobs: Option<Arc<CredentialJobsService>>,
    wasi_health: Option<Arc<plugin_supervision::WasiHealthService>>,
    worker_supervision: Option<Arc<plugin_supervision::WorkerSupervisionService>>,
    scheduler: Option<Arc<SchedulerService>>,
    background: access::detached_writes::DetachedWrites,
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
        Box::pin(self.serve_with_registered_models(catalog, gateway, stop, false)).await
    }

    /// Assemble the service user's Settings. Project providers are loaded only for authorized workspaces.
    pub async fn serve_with_settings_models<G: KernelTextGateway + 'static>(
        self,
        gateway: G,
        stop: impl Future<Output = ()> + Send + 'static,
    ) -> io::Result<()> {
        Box::pin(self.serve_with_settings_models_inner(gateway, stop, false)).await
    }

    pub(crate) async fn serve_with_settings_models_inner<G: KernelTextGateway + 'static>(
        mut self,
        gateway: G,
        stop: impl Future<Output = ()> + Send + 'static,
        acp_host: bool,
    ) -> io::Result<()> {
        if self.maintenance {
            return self.serve_until(stop).await;
        }
        let prepared: io::Result<_> = (|| {
            let settings = self
                .runtime
                .context()
                .get::<ModelProviderSettings>()
                .map_err(io::Error::other)?;
            let user = user_model_settings(&settings)?;
            let management = Arc::new(ProviderManagement::new(settings, user.unwrap_or_default())?);
            let (model, registrations) = management
                .published_settings()
                .startup_routes(SETTINGS_MODEL_CONNECTIONS)?;
            Ok((management, model, registrations))
        })();
        let (management, default_model, registrations) = match prepared {
            Ok(prepared) => prepared,
            Err(error) => {
                self.abort_startup(ReasonCode::InvalidConfiguration).await;
                return Err(error);
            }
        };
        if registrations.is_empty() && self.require_no_wasi_routes().is_err() {
            return self.serve_until(stop).await;
        }
        self.require_no_wasi_routes()?;
        Box::pin(self.serve_with_custom_registrations(
            default_model,
            CustomModelPluginConfig::from_registrations(registrations),
            Some(management),
            acp_host,
            gateway,
            stop,
        ))
        .await
    }

    /// 装配 Custom 插件的网关和存储，挂载模型服务并启动调度。
    pub async fn serve_with_custom_models<G: KernelTextGateway + 'static>(
        self,
        config: CustomModelConfig,
        gateway: G,
        stop: impl Future<Output = ()> + Send + 'static,
    ) -> io::Result<()> {
        Box::pin(self.serve_with_custom_models_inner(config, gateway, stop, false)).await
    }

    pub(crate) async fn serve_with_custom_models_inner<G: KernelTextGateway + 'static>(
        mut self,
        config: CustomModelConfig,
        gateway: G,
        stop: impl Future<Output = ()> + Send + 'static,
        acp_host: bool,
    ) -> io::Result<()> {
        if self.maintenance {
            return self.serve(stop, None).await;
        }
        self.require_no_wasi_routes()?;
        let default_model = config.default_model().clone();
        let custom = match CustomModelPluginConfig::with_discovery(config, |base_url, bearer| {
            Ok(Arc::new(HttpsModelGateway::new(base_url, bearer)?))
        }) {
            Ok(custom) => custom,
            Err(error) => {
                self.abort_startup(ReasonCode::InvalidConfiguration).await;
                return Err(error);
            }
        };
        Box::pin(self.serve_with_custom_registrations(
            default_model,
            custom,
            None,
            acp_host,
            gateway,
            stop,
        ))
        .await
    }

    async fn serve_with_custom_registrations<G: KernelTextGateway + 'static>(
        mut self,
        default_model: ModelRef,
        custom: CustomModelPluginConfig,
        management: Option<Arc<ProviderManagement>>,
        acp_host: bool,
        gateway: G,
        stop: impl Future<Output = ()> + Send + 'static,
    ) -> io::Result<()> {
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
        let custom = match self.storage() {
            Some(storage) => custom.with_catalog_storage(
                storage,
                self.data_dir.join("db").join("model-catalog.sqlite"),
            ),
            None => custom,
        };
        let workspace = Arc::new(crate::model_provider_http::ModelWorkspaceAccess(
            (&self.state).into(),
        ));
        let custom = custom.with_http(match &management {
            Some(management) => management.http_config(workspace, SETTINGS_MODEL_CONNECTIONS),
            None => codeagent_plugin_model_custom::HttpConfig::probe_only(
                workspace,
                SETTINGS_MODEL_CONNECTIONS,
            ),
        });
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
        if let Some(management) = management {
            if let Err(error) = models.bind_settings_projects(
                catalog.clone(),
                management.published_settings(),
                SETTINGS_MODEL_CONNECTIONS,
                move |project| {
                    ProjectModelSettings::resolve(project)
                        .and_then(|file| management.project_document(Some(&file)))
                },
            ) {
                self.abort_startup(ReasonCode::InvalidConfiguration).await;
                return Err(error);
            }
        }
        Box::pin(self.serve_with_registered_models(catalog, gateway, stop, acp_host)).await
    }

    async fn serve_with_registered_models<G: KernelTextGateway + 'static>(
        mut self,
        catalog: Arc<LlmRuntime>,
        gateway: G,
        stop: impl Future<Output = ()> + Send + 'static,
        acp_host: bool,
    ) -> io::Result<()> {
        let Some(store) = self.state.storage.clone() else {
            self.abort_startup(ReasonCode::RuntimeUnavailable).await;
            return Err(io::Error::other("model selection requires session storage"));
        };
        let context = self.runtime.context();
        let transcript_models = (|| {
            let sessions = context.get::<SessionService>().map_err(io::Error::other)?;
            let metadata = context
                .get::<SessionMetaService>()
                .map_err(io::Error::other)?;
            let mut models = TranscriptModelStore::new(sessions, metadata);
            use codeagent_plugin_session_management::codeagent::transcript::PendingInits;
            if let Ok(pending) = context.get::<PendingInits>() {
                models = models.with_pending_transcripts(move |id| {
                    pending.call(|store, _| store.is_pending(id)).map_err(|_| {
                        codeagent_plugin_model_selection::TranscriptModelError::Unavailable
                    })
                });
            }
            Ok::<_, io::Error>(models)
        })();
        let transcript_models = match transcript_models {
            Ok(store) => store,
            Err(error) => {
                self.abort_startup(ReasonCode::RuntimeUnavailable).await;
                return Err(error);
            }
        };
        let resolver_catalog = catalog.clone();
        let transcript_catalog = catalog.clone();
        // 目录读取回调捕获状态快照，必须在构造回调前绑定目录句柄。
        self.state.bind_model_catalog(catalog.clone());
        let mut selection_config = SelectionConfig::new(Arc::new(store.clone()), catalog.clone())
            .with_model_resolver(Arc::new(move |scope, model| {
                codeagent_plugin_cac_llm::resolve_model_reference(&resolver_catalog, scope, model)
            }))
            .with_transcript_models(transcript_models)
            .with_catalog_fallback(Arc::new(move |routes| {
                codeagent_plugin_cac_llm::first_available_text_model(&transcript_catalog, routes)
            }));
        let transcript_inputs = Arc::new(crate::model_scope::ModelScopeInputs::from(&self.state));
        let transcript_scope = Arc::downgrade(&transcript_inputs);
        selection_config =
            selection_config.with_transcript_scope(Arc::new(move |session_id, owner| {
                let inputs = transcript_scope
                    .upgrade()
                    .ok_or(ModelSelectionError::Unavailable)?;
                crate::model_http::transcript_model_routes(&inputs, session_id, owner)
            }));
        let catalog_reader = Arc::new(self.state.model_catalog_reader());
        let reader = Arc::downgrade(&catalog_reader);
        selection_config = selection_config.with_catalog_reader(Arc::new(move |scope| {
            let reader = reader.upgrade();
            Box::pin(async move {
                let reader =
                    reader.ok_or_else(|| io::Error::other("model catalog host stopped"))?;
                reader.model_catalog_snapshot(scope).await
            })
        }));
        let scope_inputs = Arc::downgrade(&transcript_inputs);
        selection_config = selection_config.with_catalog_scope_resolver(Arc::new(
            move |caller: CatalogCaller<'_>, query, config_providers| {
                let inputs = scope_inputs.upgrade();
                let owner = caller.owner.map(str::to_owned);
                let launcher = caller.launcher;
                let native_resident = caller.native_resident;
                let query = query.clone();
                Box::pin(async move {
                    crate::model_http::resolve_catalog_scope(
                        inputs
                            .ok_or(CatalogScopeError::Unavailable)?
                            .as_ref()
                            .clone(),
                        CatalogCaller {
                            owner: owner.as_deref(),
                            launcher,
                            native_resident,
                        },
                        &query,
                        config_providers,
                    )
                    .await
                    .map_err(|error| match error {
                        crate::model_http::ModelHttpError::MissingCatalogScope => {
                            CatalogScopeError::MissingCatalogScope
                        }
                        crate::model_http::ModelHttpError::InvalidSelector => {
                            CatalogScopeError::InvalidSelector
                        }
                        crate::model_http::ModelHttpError::WorkspaceNotFound => {
                            CatalogScopeError::WorkspaceNotFound
                        }
                        _ => CatalogScopeError::Unavailable,
                    })
                })
            },
        ));
        selection_config = selection_config
            .with_refresh_publisher(catalog_publisher(&self.state, "providers.refreshed"))
            .with_catalog_changed(catalog_publisher(&self.state, "catalog.model.updated"));
        // 两个 HTTP 写入口共用 Settings 的写锁和通知判定。按请求查找当前代次。
        let preference_inputs = Arc::downgrade(&transcript_inputs);
        selection_config = selection_config.with_default_model_updater(Arc::new(
            move |selector, scope, requested| {
                let inputs = preference_inputs
                    .upgrade()
                    .ok_or(ModelSelectionError::Unavailable)?;
                // Settings 暂不可用时拒绝写入，避免绕过写锁和全局通知。
                let settings = inputs
                    .context
                    .as_ref()
                    .and_then(|ctx| ctx.get::<UserGlobalSettings>().ok())
                    .ok_or(ModelSelectionError::Unavailable)?;
                settings
                    .call(|settings, _| settings.update_default_model(selector, scope, requested))
                    .map_err(|_| ModelSelectionError::Unavailable)?
            },
        ));
        let provider_credentials =
            Arc::new((self.state.auth_token.clone(), self.state.devices.clone()));
        let providers_read_credentials = Arc::downgrade(&provider_credentials);
        selection_config = selection_config.with_providers_read_check(Arc::new(move |headers| {
            providers_read_credentials
                .upgrade()
                .is_some_and(|credentials| {
                    ServerState::identify_with_credentials(
                        credentials.0.as_deref(),
                        credentials.1.as_ref(),
                        headers,
                        crate::device_credentials::TokenScope::ProvidersRead,
                    )
                    .is_some()
                })
        }));
        if let Ok(custom) = context.get::<CustomModels>() {
            let refresh_inputs = Arc::downgrade(&transcript_inputs);
            let refresh_models = custom.clone();
            let refresh_catalog = catalog.clone();
            selection_config =
                selection_config.with_catalog_refresh(Arc::new(move |scope, trigger| {
                    let inputs = refresh_inputs.upgrade();
                    let models = refresh_models.clone();
                    let runtime = refresh_catalog.clone();
                    Box::pin(async move {
                        let inputs =
                            inputs.ok_or_else(|| io::Error::other("catalog host stopped"))?;
                        let settings = inputs
                            .context
                            .as_ref()
                            .and_then(|ctx| ctx.get::<ModelProviderSettings>().ok());
                        let project =
                            crate::model_scope::selection_workspace(Some(inputs), scope.clone())
                                .await;
                        let mode = match trigger {
                            CatalogTrigger::List => RefreshMode::Cold,
                            CatalogTrigger::Periodic => RefreshMode::Periodic,
                            CatalogTrigger::Force(at) => RefreshMode::Force(at),
                        };
                        SETTINGS_MODEL_CONNECTIONS
                            .refresh_catalog(models, runtime, scope, project, mode, move || {
                                let settings = settings.ok_or_else(|| {
                                    io::Error::other("model settings unavailable")
                                })?;
                                user_model_settings(&settings)
                            })
                            .await
                    })
                }));
            let sync_inputs = Arc::downgrade(&transcript_inputs);
            let models = custom.clone();
            selection_config = selection_config.with_settings_sync(move |scope, model, user| {
                let inputs = sync_inputs.upgrade();
                let models = models.clone();
                async move {
                    let project = crate::model_scope::selection_workspace(inputs, scope).await;
                    codeagent_plugin_model_custom::sync_selection(models, project, model, user)
                        .await
                }
            });
            let project_catalog = catalog.clone();
            selection_config = selection_config.with_project_default(move |scope| {
                custom
                    .call(|models, _| models.resolved_project_default(&project_catalog, scope))
                    .map_err(|_| ModelSelectionError::Unavailable)?
                    .map_err(|_| ModelSelectionError::Unavailable)
            });
        }
        let provider_settings = match self.state.model_provider_settings() {
            Ok(settings) => settings,
            Err(error) => {
                self.abort_startup(ReasonCode::RuntimeUnavailable).await;
                return Err(error);
            }
        };
        if let Some(management) = provider_settings {
            let settings = management.clone();
            let settings_catalog = catalog.clone();
            selection_config = selection_config.with_settings_default(move |scope| {
                settings
                    .settings_default(&settings_catalog, scope)
                    .map_err(|_| ModelSelectionError::Unavailable)
            });
            selection_config = selection_config.with_named_defaults(
                move |model| {
                    management
                        .model_display_name(None, model)
                        .map_err(|_| ModelSelectionError::Unavailable)
                },
                move |scope, model, name| store.write_default_with_name(scope, model, name),
            );
        }
        if let Err(error) = self
            .runtime
            .mount_service::<_, ModelSelector>(ModelSelectionPlugin, selection_config)
            .await
        {
            self.abort_startup(ReasonCode::RuntimeUnavailable).await;
            return Err(error);
        }
        if let Err(error) = self
            .runtime
            .mount_service::<_, LlmRuntimeService>(LlmRuntimePlugin, ())
            .await
        {
            self.abort_startup(ReasonCode::RuntimeUnavailable).await;
            return Err(error);
        }
        super::runtime_plugins::mount_compact_llm(&mut self.runtime, acp_host).await?;
        // 对话运行时依赖模型服务，必须在模型服务发布之后再挂载。
        let tool_runtime = self.tool_runtime();
        super::runtime_plugins::mount_agent_runtime(
            &mut self.runtime,
            tool_runtime.as_deref(),
            &mut self.state,
            &self.data_dir,
        )
        .await?;
        let gateway = self.bind_tool_gateway(gateway).await?;
        let settings = crate::scheduler::SchedulerSettings::from(&self.runtime_profile);
        let checkpoint_key = self.checkpoint_key.take();
        self.serve(
            stop,
            Some(Box::new(move |input, signal| {
                Box::pin(crate::scheduler::run_model_catalog(
                    input.state,
                    input.maintenance_dispatch,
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
        mut self,
        stop: impl Future<Output = ()> + Send + 'static,
    ) -> io::Result<()> {
        self.require_no_wasi_routes()?;
        if !self.maintenance {
            if self
                .runtime
                .service::<core_runtime_services::llm::profiles::SessionProfiles>()
                .is_ok()
                && self.runtime.service::<LlmRuntimeService>().is_err()
            {
                self.runtime
                    .mount_service::<_, LlmRuntimeService>(
                        LlmRuntimePlugin::for_session_profiles(),
                        (),
                    )
                    .await?;
            }
            let tool_runtime = self.tool_runtime();
            super::runtime_plugins::mount_agent_runtime(
                &mut self.runtime,
                tool_runtime.as_deref(),
                &mut self.state,
                &self.data_dir,
            )
            .await?;
        }
        self.serve(stop, None).await
    }

    /// 为固定 Worker 发布对话运行时，供权限评估等独立模型调用使用。
    pub async fn serve_with_worker_model<G: KernelTextGateway + 'static>(
        mut self,
        provider: VerifiedWorkerProvider,
        gateway: G,
        stop: impl Future<Output = ()> + Send + 'static,
    ) -> io::Result<()> {
        if self.maintenance {
            return self.serve(stop, None).await;
        }
        self.require_no_wasi_routes()?;
        self.publish_fixed_model(fixed_provider_catalog(
            provider.model_ref(),
            Arc::new(provider.clone()),
        )?)
        .await?;
        self.serve_with_model(provider, gateway, stop).await
    }

    /// Publish the same fixed provider to the session loop and the turn scheduler.
    pub(super) async fn publish_fixed_model(&mut self, catalog: LlmRuntime) -> io::Result<()> {
        if let Err(error) = self
            .runtime
            .mount_service::<_, LlmRuntimeService>(LlmRuntimePlugin::for_fixed_catalog(catalog), ())
            .await
        {
            self.abort_startup(ReasonCode::RuntimeUnavailable).await;
            return Err(error);
        }
        // 固定模型与动态目录一样，需要在发布推理服务后为手动压缩注册摘要引擎。
        super::runtime_plugins::mount_compact_llm(&mut self.runtime, false).await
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
            None,
            gateway,
            stop,
        )
        .await
    }

    pub(super) async fn serve_with_model_inner<P, G>(
        mut self,
        provider: P,
        is_provider_active: fn(&P) -> bool,
        model_route: Option<model_access_contracts::services::ModelProviderService>,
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
        let tool_runtime = self.tool_runtime();
        super::runtime_plugins::mount_agent_runtime(
            &mut self.runtime,
            tool_runtime.as_deref(),
            &mut self.state,
            &self.data_dir,
        )
        .await?;
        self.serve(
            stop,
            Some(Box::new(move |input, signal| {
                Box::pin(async move {
                    let mut scheduler = crate::scheduler::TurnScheduler::new(provider, gateway)
                        .with_provider_readiness(is_provider_active)
                        .with_model_route(model_route);
                    if let Some(key) = checkpoint_key {
                        scheduler = scheduler.with_checkpoint_key(&key);
                    }
                    if let Some(ranker) = wasi_memory {
                        scheduler = scheduler.with_memory_ranker(ranker);
                    }
                    scheduler
                        .run_with_maintenance(
                            input.state,
                            input.maintenance_dispatch,
                            settings,
                            signal,
                        )
                        .await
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
    async fn mount_http_services(
        runtime: &mut super::builtin_runtime::BuiltinRuntime,
        data_dir: &std::path::Path,
    ) -> io::Result<()> {
        let primitive = super::host_assembly::mount_serving_service::<
            _,
            core_runtime_services::CorePrimitivesService,
        >(runtime, data_dir, || {
            (
                codeagent_plugin_core_primitives::CorePrimitivesPlugin,
                agent_runtime_activity::DetachedWrites::default(),
            )
        })
        .await?;
        runtime.bind_primitives(primitive);
        let debug_scope = runtime.health_observer();
        super::host_assembly::mount_serving_service::<
            _,
            core_runtime_services::PluginFrameworkService,
        >(runtime, data_dir, || {
            (
                codeagent_plugin_plugin_framework::PluginFrameworkPlugin,
                debug_scope,
            )
        })
        .await?;
        super::host_assembly::mount_serving_service::<
            _,
            debug_sessions_contracts::DebugSessionsService,
        >(runtime, data_dir, || {
            (codeagent_plugin_debug_sessions::DebugSessionsPlugin, ())
        })
        .await?;
        super::host_assembly::mount_serving_service::<_, core_runtime_services::CliCommandsService>(runtime, data_dir,
                || (codeagent_plugin_cli_integration::CliIntegrationPlugin,
                (),),
)
            .await?;
        Ok(())
    }

    async fn mount_serving_services(
        &mut self,
        signal: &watch::Receiver<bool>,
        primary_signal: &watch::Receiver<bool>,
        stop_primary: &watch::Sender<bool>,
        publish_notice: watch::Sender<Option<maintenance_notice::MaintenanceNotice>>,
        paused_on_start: bool,
        start_scheduler: Option<LaunchScheduler>,
    ) -> io::Result<ServingServices> {
        let storage_watch = if !self.maintenance && self.state.storage.is_some() {
            Some(
                super::host_assembly::mount_serving_service::<
                    _,
                    runtime_maintenance::PrimaryWatchService,
                >(&mut self.runtime, &self.data_dir, || {
                    (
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
                })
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
        Ok(ServingServices {
            storage_watch,
            desktop_delivery,
            credential_jobs,
            wasi_health,
            worker_supervision,
            scheduler,
            background,
        })
    }

    async fn prepare_maintenance_startup(&mut self) -> io::Result<MaintenanceStartup> {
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
        Ok(MaintenanceStartup {
            operator_store,
            paused_on_start,
            deferred_settlement,
            maintenance_dispatch,
            startup_drain,
        })
    }

    fn serving_plugin_admins(
        &self,
    ) -> io::Result<(
        plugin_admin_runtime::PluginAdminRegistry,
        Option<super::worker_health::FixedWorkerHealth>,
    )> {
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
        Ok((plugin_admins, fixed_worker_health))
    }

    async fn mount_file_jobs(
        &mut self,
        enabled: bool,
        stop: &watch::Receiver<bool>,
    ) -> io::Result<Option<Arc<FileMaintenanceService>>> {
        if enabled {
            super::host_assembly::mount_serving_service::<_, FileMaintenanceService>(
                &mut self.runtime,
                &self.data_dir,
                || (FileMaintenancePlugin, stop.clone()),
            )
            .await
            .map(Some)
        } else {
            Ok(None)
        }
    }

    async fn serve_inner(
        mut self,
        stop: impl Future<Output = ()> + Send + 'static,
        start_scheduler: Option<LaunchScheduler>,
    ) -> io::Result<()> {
        let artifact_gateway = self.artifact_gateway();
        // 恢复维护只保留诊断入口，未挂载配置服务，不能再启动依赖它的权限业务插件。
        if !self.maintenance {
            super::runtime_plugins::mount_permissions(
                &mut self.runtime,
                &mut self.state,
                &self.data_dir,
            )
            .await?;
        }
        let startup_directory = std::env::current_dir().ok().map(Arc::from);
        let launcher_renewal_started = Instant::now();
        let snapshots = self.snapshot_capture()?;
        let MaintenanceStartup {
            operator_store,
            paused_on_start,
            deferred_settlement,
            maintenance_dispatch,
            startup_drain,
        } = self.prepare_maintenance_startup().await?;
        let (plugin_admins, fixed_worker_health) = self.serving_plugin_admins()?;
        let (stop_primary, primary_signal) = watch::channel(false);
        let file_jobs = self
            .mount_file_jobs(operator_store.is_some(), &primary_signal)
            .await?;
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
        let ServingServices {
            storage_watch,
            desktop_delivery,
            credential_jobs,
            wasi_health,
            worker_supervision,
            scheduler,
            background,
        } = self
            .mount_serving_services(
                &signal,
                &primary_signal,
                &stop_primary,
                publish_notice,
                paused_on_start,
                start_scheduler,
            )
            .await?;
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
        let PreparedListener {
            listener_lease,
            emergency_publisher,
        } = prepare_listener(
            &self.http,
            self.managed_plugin_emergency_publisher.take(),
            !self.launcher_credential_renewals.is_empty(),
        )?;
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
            self.bucket.clone(),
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
        let final_backup = self.backup.clone();
        self.backup_status.retention_days = self
            .backup
            .as_ref()
            .map(backup_scheduler::BackupScheduler::retention_days);
        let backup = self
            .backup
            .take()
            .zip(file_jobs.as_ref())
            .map(|(scheduler, jobs)| {
                let backup_lock = self.instance_lock.clone();
                jobs.start(|signal| {
                    codeagent_plugin_updates_and_operations::backup::scheduler::spawn(
                        scheduler,
                        signal,
                        backup_lock,
                        background.clone(),
                    )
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
        self.state.host.host_config = Some(self.data_dir.join("host.json"));
        let sdk_ready = self.readiness.sdk.is_some();
        let monitor =
            (self.state.host.resident.is_some() && !self.maintenance && !sdk_ready).then(|| {
                super::host_activity::Monitor {
                    state: self.state.clone(),
                    teams: self
                        .runtime
                        .service::<agent_team_contracts::AgentTeamService>()
                        .ok(),
                    background: background.clone(),
                    access: access.clone(),
                    lock: self.instance_lock.clone(),
                    config: self.data_dir.join("host.json"),
                }
            });
        let idle = monitor.clone();
        let server_stop = shutdown.clone();
        let mut serving_stop = Box::pin(async move {
            tokio::select! {
                () = async move {
                    match idle {
                        Some(monitor) => monitor.wait().await,
                        None => std::future::pending::<()>().await,
                    }
                } => {}
                () = stop => {}
                () = wait_for_shutdown(Some(interrupted)) => {}
            }
            let _ = server_stop.send(true);
        });
        if let Some(scheduler) = &scheduler {
            scheduler.start(
                SchedulerInput {
                    state: self.state.clone(),
                    maintenance_dispatch: maintenance_dispatch.clone(),
                },
                primary_signal.clone(),
                self.instance_lock.clone(),
            )?;
            if let Some(drained) = startup_drain {
                drained.await.map_err(io::Error::other)??;
            }
        }
        let operator_control = if operator_store.as_ref().zip(snapshots.as_ref()).is_some() {
            let control = super::host_assembly::mount_serving_service::<
                _,
                operator_maintenance::Control,
            >(&mut self.runtime, &self.data_dir, || {
                (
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
            })
            .await?;
            Some(control.as_ref().clone())
        } else {
            None
        };
        let BackgroundTasks {
            store,
            snapshot_checks,
            desktop_task,
            audit_retention,
            model_credential_cleanup,
        } = start_background_tasks(
            BackgroundTaskContext {
                state: &self.state,
                maintenance: self.maintenance,
                data_dir: &self.data_dir,
                instance_lock: &self.instance_lock,
                snapshot_wake: &self.snapshot_wake,
            },
            snapshots.as_ref(),
            file_jobs.as_deref(),
            desktop_delivery.as_deref(),
            credential_jobs.as_deref(),
            &notices,
            &background,
        )?;
        // 在移动 ServerState 到路由前复核重挂接目标，失败时跳过业务接纳。
        let reattachment_readiness = prepare_http_services(
            &mut self.runtime,
            &self.state,
            &self.data_dir,
            self.builtin_reattachment.as_ref(),
        )
        .await?;
        let replacements = async {
            if !self.maintenance {
                super::runtime_plugins::mount_session_http(&mut self.runtime, &self.data_dir)
                    .await?;
                // goal 的 HTTP 路由、`/goal` 命令和模型评估同样只在 `apply` 时解析一次可选依赖，
                // 所以也放在 HTTP 服务发布之后。
                let tool_runtime = self.state.tool_runtime.clone();
                super::runtime_plugins::mount_execution_plans(
                    &mut self.runtime,
                    &self.data_dir,
                    tool_runtime.as_deref(),
                )
                .await?;
            }
            if self.transport.sse {
                let slot = "codeagent.event-http";
                let replacement =
                    super::host_assembly::take_serving_replacement(&self.runtime.context(), slot)?;
                if let Some(replacement) = replacement {
                    super::host_assembly::mount_selected_replacement(
                        slot,
                        replacement,
                        &mut self.runtime,
                        &self.data_dir,
                    )
                    .await?;
                } else {
                    self.runtime
                        .mount(
                            core_contracts::PluginId::from(slot),
                            crate::events::http_plugin::Plugin,
                            crate::events::http_plugin::config(self.state.clone()),
                        )
                        .await?;
                }
            }
            if !self.maintenance {
                super::host_assembly::finish_replacements(&self.runtime)?;
            }
            Ok::<(), io::Error>(())
        };
        {
            let result = if self.readiness.assembly.is_some() {
                tokio::select! {
                    biased;
                    () = &mut serving_stop => Err(io::Error::new(
                        io::ErrorKind::Interrupted,
                        "core assembly cancelled before readiness",
                    )),
                    result = replacements => result,
                }
            } else {
                replacements.await
            };
            if let Err(error) = result {
                stop_primary.send_replace(true);
                shutdown.send_replace(true);
                self.abort_startup(ReasonCode::RuntimeUnavailable).await;
                return Err(error);
            }
        }
        let turn_submission_state = Arc::new(self.state.clone());
        if !self.maintenance {
            // 模型目录、选择器与凭据作用域此时已经绑定；端口实现需要这份最终状态。
            self.runtime
                .mount_service::<_, skill_command_contracts::UserTurnSubmissionService>(
                    codeagent_plugin_slash_command::TurnSubmissionPublisher,
                    std::sync::Arc::new(skill_command_contracts::UserTurnSubmissionService::new(
                        crate::slash_commands::HostTurnSubmission::new(Arc::downgrade(
                            &turn_submission_state,
                        )),
                    )),
                )
                .await?;
        }
        let sdk_ready_token = self.readiness.sdk.map(|output| {
            self.state
                .auth_token
                .clone()
                .map(|token| (output, zeroize::Zeroizing::new(token)))
                .ok_or_else(|| io::Error::other("SDK server requires a launcher credential"))
        });
        let execution_recovery = self.state.host.execution_recovery.clone();
        let agent_recovery = if !self.maintenance && !paused_on_start {
            super::runtime_plugins::pending_agent_recovery(&self.state)?
        } else {
            None
        };
        let resident = self.state.host.resident.is_some();
        let (mut app, direct_routes) = build_router(
            RouterContext {
                boot_id: self.state.host.boot_id.clone(),
                monitor,
                resident,
                state: self.state,
                transport: self.transport,
                release_routes,
                sdk_ready,
                plugin_http: self.http.clone(),
                edge: self
                    .runtime
                    .service::<edge_plugin::EdgeService>()
                    .map_err(io::Error::other)?,
                data_dir: self.data_dir.clone(),
                deletion_fence: self.deletion_fence,
                plugin_inventory: self.plugin_inventory,
                hot_profile: self.hot_profile,
                desktop_notifications: self.desktop_notifications,
                wasi_online: self.wasi_online,
                health_check,
                signal: signal.clone(),
                shutdown: shutdown.clone(),
                manual_backup,
                diagnostics,
                startup_directory,
                access,
                diagnostic_metrics,
                operator_control,
                diagnostics_available,
                notices,
                plugin_admins,
                fixed_worker_health,
                maintenance: self.maintenance,
            },
            self.runtime.health_observer(),
        )?;
        let reattachment = complete_listener_startup(
            ListenerRecovery {
                data_dir: &self.data_dir,
                instance_lock: &self.instance_lock,
                status_file: &self.status_file,
                backup_status: &mut self.backup_status,
                recovery_started: self.verified_backup_recovery_started,
                pending: self.builtin_reattachment.take(),
                reattachment_readiness,
                store: store.clone(),
            },
            &mut serving_stop,
        )
        .await;
        let reattachment_incomplete = !matches!(&reattachment, Ok(true));
        if !reattachment_incomplete
            && std::env::var_os("CODEAGENT_BOOTSTRAP_ACCEPTANCE_TRACE").as_deref()
                == Some(std::ffi::OsStr::new("1"))
        {
            let plugins = self
                .runtime
                .health_observer()
                .acceptance_inventory(&self.runtime.context());
            match self.http.route_inventory() {
                Ok(routes) => {
                    let routes: Vec<_> = routes.iter().map(|route| serde_json::json!({
                        "method": route.method.as_str(), "path": route.path.as_ref(),
                        "owner": route.plugin_name.as_ref(), "operation": route.operation_id,
                        "auth": route.auth.map(|auth| format!("{auth:?}")),
                    })).collect();
                    eprintln!(
                        "bootstrap-acceptance-inventory {}",
                        serde_json::json!({
                            "plugins": plugins, "routes": routes,
                            "direct_routes": direct_routes.iter().map(|(method, path)| (method.as_str(), path)).collect::<Vec<_>>(),
                        })
                    );
                }
                Err(error) => {
                    eprintln!("bootstrap acceptance inventory failed: {:?}", error.kind())
                }
            }
        }
        if release_available {
            app = app.layer(Extension(super::releases::Available));
        }
        app = app.layer(Extension(self.backup_status));
        let post_startup_trim = if resident {
            crate::runtime::release_startup_memory();
            let mut stop_rx = stop_primary.subscribe();
            Some(tokio::spawn(async move {
                tokio::select! {
                    _ = tokio::time::sleep(std::time::Duration::from_secs(4)) => {
                        crate::runtime::release_startup_memory();
                    }
                    _ = stop_rx.changed() => {}
                }
            }))
        } else {
            None
        };
        let (served, launcher_credential_tasks) = listen(
            ListenerStartup {
                agent_recovery,
                migration_backup: (!self.maintenance).then(|| self.data_dir.join("backups")),
                http: self.http,
                app,
                address,
                sdk_ready_token,
                assembly_ready: self.readiness.assembly,
                route_inventory: self.readiness.routes,
                reattachment,
                listener_lease,
                launcher_renewal_started,
                launcher_credential_renewals: self.launcher_credential_renewals,
                credential_jobs,
                emergency_credentials,
                emergency_publisher,
                stop_primary: stop_primary.clone(),
            },
            serving_stop,
        )
        .await?;
        tracing::debug!(phase = ?LifecyclePhase::StopAdmission, "Core lifecycle phase entered");
        drop(primary_stop_on_drop);
        let _ = shutdown.send(true);
        stop_primary.send_replace(true);
        if let Some(trim_task) = post_startup_trim {
            let _ = trim_task.await;
        }
        tracing::debug!(phase = ?LifecyclePhase::Drain, "Core lifecycle phase entered");
        drain_serving_tasks(
            launcher_credential_tasks,
            wasi_health,
            storage_watch,
            maintenance_credential_task,
            access_for_drain,
            model_credential_cleanup,
            desktop_task,
        )
        .await;
        finish_serving(
            ShutdownTasks {
                execution_recovery,
                served,
                backup,
                scheduler,
                worker_supervision,
                attachment_gc,
                audit_retention,
                snapshot_checks,
                store,
                snapshots,
                final_backup,
                reattachment_incomplete,
                platform_login: self.platform_login.take(),
            },
            &mut self.runtime,
            &artifact_gateway,
            &self.status_file,
            self.instance_lock,
            stop_on_drop,
        )
        .await
    }
}

async fn drain_serving_tasks(
    launcher_credential_tasks: Vec<credential_jobs::Completion>,
    wasi_health: Option<Arc<plugin_supervision::WasiHealthService>>,
    storage_watch: Option<Arc<runtime_maintenance::PrimaryWatchService>>,
    maintenance_credential_task: Option<credential_jobs::Completion>,
    access_for_drain: access::LocalAccess,
    model_credential_cleanup: Option<credential_jobs::Completion>,
    desktop_task: Option<credential_jobs::Completion>,
) {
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
}

struct RouterContext {
    boot_id: String,
    monitor: Option<super::host_activity::Monitor>,
    state: ServerState,
    transport: codeagent_plugin_configuration_and_feature_flags::Transport,
    release_routes: agent_plugin_http::HostRoutes,
    sdk_ready: bool,
    resident: bool,
    edge: Arc<edge_plugin::EdgeService>,
    plugin_http: Arc<core_runtime_services::http_server::HttpServerService>,
    data_dir: std::path::PathBuf,
    deletion_fence: super::SessionDeletionFence,
    plugin_inventory: Option<crate::InstalledPluginInventory>,
    hot_profile: Option<hot_profile::HotProfile>,
    desktop_notifications: bool,
    wasi_online: Option<super::wasi_online::WasiOnline>,
    health_check: manual_health::Context,
    signal: watch::Receiver<bool>,
    shutdown: watch::Sender<bool>,
    manual_backup: manual_backup::ManualBackup,
    diagnostics: diagnostics::Context,
    startup_directory: Option<Arc<std::path::Path>>,
    access: access::LocalAccess,
    diagnostic_metrics: diagnostics::metrics::Metrics,
    operator_control: Option<operator_maintenance::Control>,
    diagnostics_available: Option<diagnostics::Available>,
    notices: maintenance_notice::MaintenanceNotices,
    plugin_admins: plugin_admin_runtime::PluginAdminRegistry,
    fixed_worker_health: Option<super::worker_health::FixedWorkerHealth>,
    maintenance: bool,
}

/// 汇总各插件在未挂载时仍需对外声明的路由。只收集声明，不包含处理器。
///
/// 维护模式不挂载业务插件，通知路由由宿主的维护告警入口接管，因此不声明
/// 通知接口的 503 回退，避免回退抢先于维护告警。
fn declared_http_routes(maintenance: bool) -> &'static [agent_plugin_http::DeclaredRoute] {
    static NORMAL: std::sync::OnceLock<Vec<agent_plugin_http::DeclaredRoute>> =
        std::sync::OnceLock::new();
    static MAINTENANCE: std::sync::OnceLock<Vec<agent_plugin_http::DeclaredRoute>> =
        std::sync::OnceLock::new();
    let routes = if maintenance { &MAINTENANCE } else { &NORMAL };
    routes.get_or_init(|| {
        let mut routes = Vec::new();
        routes.extend_from_slice(codeagent_plugin_configuration_and_feature_flags::HTTP_ROUTES);
        routes.extend_from_slice(codeagent_plugin_hook_management::HTTP_ROUTES);
        routes.extend_from_slice(codeagent_plugin_model_custom::HTTP_ROUTES);
        routes.extend_from_slice(codeagent_plugin_model_selection::HTTP_ROUTES);
        routes.extend_from_slice(codeagent_plugin_updates_and_operations::HTTP_ROUTES);
        routes.extend_from_slice(codeagent_plugin_plugin_management::HTTP_ROUTES);
        routes.extend_from_slice(codeagent_plugin_extension_management::HTTP_ROUTES);
        routes.extend_from_slice(codeagent_plugin_authorization_and_approval::HTTP_ROUTES);
        routes.extend_from_slice(codeagent_plugin_permission_approval::HTTP_ROUTES);
        routes.extend_from_slice(codeagent_plugin_subagent_management::HTTP_ROUTES);
        routes.extend_from_slice(codeagent_plugin_tool_ask_user::HTTP_ROUTES);
        routes.extend_from_slice(codeagent_plugin_skill_management::HTTP_ROUTES);
        routes.extend_from_slice(codeagent_plugin_command_management::HTTP_ROUTES);
        routes.extend_from_slice(codeagent_plugin_slash_command::HTTP_ROUTES);
        routes.extend_from_slice(codeagent_plugin_mcp::HTTP_ROUTES);
        routes.extend_from_slice(codeagent_plugin_task_jobs::HTTP_ROUTES);
        routes.extend_from_slice(codeagent_plugin_sdk_integration::HTTP_ROUTES);
        routes.extend_from_slice(
            codeagent_plugin_sdk_integration::plugin::session_events::HTTP_ROUTES,
        );
        if !maintenance {
            routes.extend_from_slice(codeagent_plugin_sdk_integration::notifications::HTTP_ROUTES);
        }
        routes
    })
}

#[cfg(test)]
#[path = "../../tests/unit/service/direct_routes.rs"]
mod direct_routes_tests;

fn sdk_host_routes(
    sdk_ready: bool,
    resident: bool,
    origin: &str,
) -> io::Result<agent_plugin_http::HostRoutes<ServerState>> {
    let mut sdk_routes = agent_plugin_http::HostRoutes::new();
    if resident || sdk_ready {
        sdk_routes = sdk_routes
            .route(
                "/api/v1/global/health",
                agent_plugin_http::HostMethod::get(
                    core_bootstrap_transport::sdk_health::<ServerState>,
                ),
            )
            .route(
                "/api/v2/global/health",
                agent_plugin_http::HostMethod::get(
                    core_bootstrap_transport::sdk_health::<ServerState>,
                ),
            );
    }
    if resident {
        sdk_routes = sdk_routes
            .route(
                &codeagent_plugin_updates_and_operations::shared_host::routes::web_start()?,
                agent_plugin_http::HostMethod::post(core_bootstrap_transport::web_client::start)
                    .layer(axum::extract::DefaultBodyLimit::max(1024))
                    .layer(Extension(
                        core_bootstrap_transport::web_client::WebOrigin(origin.to_owned()),
                    )),
            )
            .route(
                core_bootstrap_transport::web_client::PAGE,
                agent_plugin_http::HostMethod::get(core_bootstrap_transport::web_client::page),
            )
            .route(
                core_bootstrap_transport::web_client::SCRIPT,
                agent_plugin_http::HostMethod::get(core_bootstrap_transport::web_client::script),
            );
    }
    Ok(sdk_routes)
}

fn build_router(
    context: RouterContext,
    health_observer: super::builtin_runtime::BuiltinRuntimeObserver,
) -> io::Result<(axum::Router, Vec<(axum::http::Method, String)>)> {
    let RouterContext {
        boot_id,
        monitor,
        state,
        transport,
        release_routes,
        sdk_ready,
        resident,
        edge,
        plugin_http,
        data_dir,
        deletion_fence,
        plugin_inventory,
        hot_profile,
        desktop_notifications,
        wasi_online,
        health_check,
        signal,
        shutdown,
        manual_backup,
        diagnostics,
        startup_directory,
        access,
        diagnostic_metrics,
        operator_control,
        diagnostics_available,
        notices,
        plugin_admins,
        fixed_worker_health,
        maintenance,
    } = context;
    let work_items = super::execution_recovery::work_items::routes(state.clone());
    let model_credential_routes = model_credentials::routes(state.clone());
    let credential_revocation_routes =
        credential_revocation::routes(state.devices.clone(), signal.clone());
    let plugin_emergency_routes =
        plugin_emergency::routes(state.storage.clone().filter(|_| !maintenance));
    let execution_recovery = state.host.execution_recovery.clone();
    let media_available = state.session_media().is_some() && state.session_service().is_some();
    let cursor_available = transport.sse && state.sse_event_bus().is_some();
    let control_routes = stop_control::routes(
        stop_control::StopControl {
            execution_recovery,
            media_available,
            monitor,
            boot_id,
            cursor_available,
            maintenance,
            signal: shutdown.clone(),
            data_dir: data_dir.clone(),
        },
        sdk_ready,
    );
    let local_routes = codeagent_plugin_session_controller::shared::observation_routes(
        agent_plugin_http::HostMethod::get(super::live_progress::read),
        agent_plugin_http::HostMethod::get(
            core_bootstrap_transport::media::download::<ServerState, access::LocalAccess>,
        ),
    )
    .route(
        manual_backup::PATH,
        agent_plugin_http::HostMethod::post(manual_backup::create)
            .layer(axum::extract::DefaultBodyLimit::max(2048)),
    )
    .route(
        "/api/v1/sessions/{session_id}/backup",
        agent_plugin_http::HostMethod::get(backup_status::get_session_backup),
    )
    .with_state(state.clone());
    // Axum 从外向内执行后挂载的中间件。观测包住访问检查，访问检查先于业务处理器。
    let sdk_routes =
        sdk_host_routes(sdk_ready, resident, access.origin())?.with_state(state.clone());
    let maintenance_routes =
        maintenance.then(|| crate::notifications::maintenance_routes(state.clone()));
    let model_projects = crate::model_scope::ModelScopeInputs::from(&state);
    let app = router_with_transport(state, transport, false)
        .merge(release_routes)
        .merge(sdk_routes)
        .merge(local_routes)
        .merge(control_routes)
        .merge(diagnostics::routes())
        .merge(manual_health::routes())
        .merge(operator_maintenance::routes())
        .merge(credential_revocation_routes)
        .merge(plugin_emergency_routes)
        .merge(hot_profile::routes())
        .merge(work_items)
        .merge(model_credential_routes);
    plugin_http.declare_routes(declared_http_routes(maintenance))?;
    let app = match maintenance_routes {
        Some(routes) => app.merge(routes),
        None => app,
    };
    let (app, direct_routes) = app.into_parts();
    let app = plugin_http
        .0
        .clone()
        .with_host_routes(edge.protect(app))?
        .layer(axum::middleware::from_fn_with_state(
            model_projects,
            crate::model_http::launcher_project,
        ));
    let backlog = crate::observability::event_connections::EventBacklog::default();
    let app = with_extensions(app, move |ext| {
        ext.insert(diagnostics.clone());
        ext.insert(manual_backup.clone());
        ext.insert(deletion_fence.clone());
        ext.insert(ShutdownSignal(signal.clone()));
        ext.insert(health_check.clone());
        ext.insert(backlog.clone());
        ext.insert(health_observer.clone());
    });
    let app = codeagent_plugin_http_server::middleware::apply(
        app,
        startup_directory,
        move |request, next| access::check(access.clone(), request, next),
        move |status, elapsed| {
            diagnostic_metrics.record(status, elapsed);
            crate::observability::record_http(status, elapsed);
        },
    );
    let desktop = desktop_notifications.then_some(crate::DesktopDeliveryDirectory(data_dir));
    let admins = (!plugin_admins.is_empty()).then_some(plugin_admins);
    let app = with_extensions(app, move |ext| {
        if let Some(wasi) = &wasi_online {
            ext.insert(wasi.clone());
        }
        if let Some(health) = &fixed_worker_health {
            ext.insert(health.clone());
        }
        if let Some(admins) = &admins {
            ext.insert(admins.clone());
        }
        if let Some(desktop) = &desktop {
            ext.insert(desktop.clone());
        }
        ext.insert(notices.clone());
        if let Some(profile) = &hot_profile {
            ext.insert(profile.clone());
        }
        if let Some(available) = &diagnostics_available {
            ext.insert(available.clone());
        }
        if let Some(inventory) = &plugin_inventory {
            ext.insert(inventory.clone());
        }
        if let Some(control) = &operator_control {
            ext.insert(control.clone());
        }
        if sdk_ready {
            ext.insert(access::SdkHealthRoutes);
        }
    });
    Ok((app, direct_routes))
}

// 鉴权前后的扩展分开注入。每个阶段只保留一份上下文，避免路由数量乘以所有扩展的大小。
pub(super) use core_bootstrap_transport::with_extensions;

struct ShutdownTasks {
    execution_recovery: Option<super::execution_recovery::Journal>,
    served: io::Result<()>,
    backup: Option<credential_jobs::Completion>,
    scheduler: Option<Arc<SchedulerService>>,
    worker_supervision: Option<Arc<plugin_supervision::WorkerSupervisionService>>,
    attachment_gc: Option<credential_jobs::Completion>,
    audit_retention: Option<credential_jobs::Completion>,
    snapshot_checks: Option<credential_jobs::Completion>,
    store: Option<super::SqliteStore>,
    snapshots: Option<Arc<snapshot_worker::SnapshotCaptureService>>,
    final_backup: Option<backup_scheduler::BackupScheduler>,
    reattachment_incomplete: bool,
    platform_login: Option<super::platform_login::PlatformLoginMount>,
}

async fn finish_serving(
    tasks: ShutdownTasks,
    runtime: &mut super::builtin_runtime::BuiltinRuntime,
    artifact_gateway: &crate::ArtifactGateway,
    status_file: &super::StatusFile,
    instance_lock: Arc<std::fs::File>,
    stop_on_drop: shutdown::StopOnDrop,
) -> io::Result<()> {
    let ShutdownTasks {
        execution_recovery,
        served,
        backup,
        scheduler,
        worker_supervision,
        attachment_gc,
        audit_retention,
        snapshot_checks,
        store,
        snapshots,
        final_backup,
        reattachment_incomplete,
        platform_login,
    } = tasks;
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
    let artifact_done = artifact_gateway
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
        tracing::debug!(phase = ?LifecyclePhase::FinalizeStorage, "Core lifecycle phase entered");
        shutdown::finalize_storage(store, snapshots, instance_lock.clone(), final_backup).await
    } else {
        Ok(())
    };
    let platform_login_done = match platform_login {
        Some(platform_login) => platform_login.close().await,
        None => Ok(()),
    };
    tracing::debug!(phase = ?LifecyclePhase::Retire, "Core lifecycle phase entered");
    let disposed = runtime.shutdown().await.map_err(io::Error::other);
    // 各清理阶段已经执行完毕。合并结果时保留先发生阶段的错误。
    let result = served
        .and(backup_done)
        .and(scheduler_done)
        .and(artifact_done)
        .and(worker_done)
        .and(attachment_gc_done)
        .and(audit_retention_done)
        .and(snapshot_checks_done)
        .map_err(|error| shutdown::phase_error(LifecyclePhase::Drain, error))
        .and(
            snapshotted
                .map_err(|error| shutdown::phase_error(LifecyclePhase::FinalizeStorage, error)),
        )
        .and(
            platform_login_done
                .and(disposed)
                .map_err(|error| shutdown::phase_error(LifecyclePhase::Retire, error)),
        );
    let reason = if reattachment_incomplete {
        ReasonCode::BuiltinPersistenceUnavailable
    } else if result.is_ok() {
        ReasonCode::Stopped
    } else {
        ReasonCode::ShutdownFailed
    };
    tracing::debug!(phase = ?LifecyclePhase::ReleaseInstance, "Core lifecycle phase entered");
    let published = status_file.publish(reason).and_then(|_| {
        if reason == ReasonCode::Stopped
            && let Some(journal) = execution_recovery
        {
            journal.confirm_shutdown()?;
        }
        Ok(())
    });
    // 已接收请求、最终快照和状态发布完成后，下一实例才可取得锁。
    drop(instance_lock);
    drop(stop_on_drop);
    let result = result.and(
        published.map_err(|error| shutdown::phase_error(LifecyclePhase::ReleaseInstance, error)),
    );
    tracing::debug!(error = ?result.as_ref().err().map(shutdown::outcome), "Core shutdown completed");
    result
}

struct PreparedListener {
    listener_lease: Option<Arc<std::net::TcpListener>>,
    emergency_publisher: Option<Arc<scoped_operator_token::PublishOperatorToken>>,
}

fn prepare_listener(
    http: &core_runtime_services::http_server::HttpServerService,
    publisher: Option<Arc<scoped_operator_token::PublishOperatorToken>>,
    renew_credentials: bool,
) -> io::Result<PreparedListener> {
    let listener_lease = (publisher.is_some() || renew_credentials)
        .then(|| http.0.listener_lease())
        .transpose()?;
    let emergency_publisher = publisher.zip(listener_lease.clone()).map(
        |(publish, lease)| -> Arc<scoped_operator_token::PublishOperatorToken> {
            Arc::new(move |address, value, expiry| {
                // 阻塞发布结束前，同一监听地址仍由原实例持有。
                let _lease = &lease;
                publish(address, value, expiry)
            })
        },
    );
    Ok(PreparedListener {
        listener_lease,
        emergency_publisher,
    })
}

struct BackgroundTasks {
    store: Option<super::SqliteStore>,
    snapshot_checks: Option<credential_jobs::Completion>,
    desktop_task: Option<credential_jobs::Completion>,
    audit_retention: Option<credential_jobs::Completion>,
    model_credential_cleanup: Option<credential_jobs::Completion>,
}

struct BackgroundTaskContext<'a> {
    state: &'a ServerState,
    maintenance: bool,
    data_dir: &'a std::path::Path,
    instance_lock: &'a Arc<std::fs::File>,
    snapshot_wake: &'a Arc<tokio::sync::Notify>,
}

fn start_background_tasks(
    BackgroundTaskContext {
        state,
        maintenance,
        data_dir,
        instance_lock,
        snapshot_wake,
    }: BackgroundTaskContext<'_>,
    snapshots: Option<&Arc<snapshot_worker::SnapshotCaptureService>>,
    file_jobs: Option<&FileMaintenanceService>,
    desktop_delivery: Option<&desktop_delivery::DesktopDeliveryService>,
    credential_jobs: Option<&CredentialJobsService>,
    notices: &maintenance_notice::MaintenanceNotices,
    background: &access::detached_writes::DetachedWrites,
) -> io::Result<BackgroundTasks> {
    let store = state.storage.clone();
    let snapshot_checks = snapshots
        .cloned()
        .zip(file_jobs)
        .map(|(snapshots, jobs)| {
            jobs.start(|signal| {
                snapshot_worker::start(
                    snapshots,
                    snapshot_wake.clone(),
                    signal,
                    instance_lock.clone(),
                    background.clone(),
                )
            })
        })
        .transpose()?;
    let desktop_task = desktop_delivery
        .map(|delivery| {
            let inbox = state.notification_inbox().filter(|_| !maintenance);
            let notices = notices.clone();
            let notice: crate::desktop_notifications::MaintenanceSource = Arc::new(move || {
                notices
                    .current()
                    .map_or(Ok(None), |notice| notice.pending())
            });
            delivery.start(
                data_dir.to_path_buf(),
                inbox,
                Some(notice),
                instance_lock.clone(),
            )
        })
        .transpose()?;
    let audit_retention = store
        .clone()
        .zip(file_jobs)
        .map(|(store, jobs)| {
            jobs.start(|signal| {
                audit_retention::spawn(store, signal, instance_lock.clone(), background.clone())
            })
        })
        .transpose()?;
    let model_credential_cleanup = state
        .model_credentials
        .clone()
        .zip(credential_jobs)
        .map(|(credentials, jobs)| jobs.start_model_cleanup(credentials, background.clone()))
        .transpose()?;
    Ok(BackgroundTasks {
        store,
        snapshot_checks,
        desktop_task,
        audit_retention,
        model_credential_cleanup,
    })
}

struct ListenerStartup {
    agent_recovery: Option<super::runtime_plugins::PendingAgentRecovery>,
    migration_backup: Option<std::path::PathBuf>,
    http: Arc<core_runtime_services::http_server::HttpServerService>,
    app: axum::Router,
    address: std::net::SocketAddr,
    sdk_ready_token: Option<
        io::Result<(
            super::sdk_ready::ReadyOutput,
            zeroize::Zeroizing<String>,
        )>,
    >,
    assembly_ready: Option<tokio::sync::oneshot::Sender<()>>,
    route_inventory: Option<super::RouteInventorySender>,
    reattachment: io::Result<bool>,
    listener_lease: Option<Arc<std::net::TcpListener>>,
    launcher_renewal_started: Instant,
    launcher_credential_renewals: Vec<Arc<credential_jobs::PublishLauncherCredential>>,
    credential_jobs: Option<Arc<CredentialJobsService>>,
    emergency_credentials: Option<scoped_operator_token::ScopedOperatorToken>,
    emergency_publisher: Option<Arc<scoped_operator_token::PublishOperatorToken>>,
    stop_primary: watch::Sender<bool>,
}

async fn listen(
    startup: ListenerStartup,
    serving_stop: impl Future<Output = ()> + Send + 'static,
) -> io::Result<(io::Result<()>, Vec<credential_jobs::Completion>)> {
    let ListenerStartup {
        agent_recovery,
        migration_backup,
        http,
        app,
        address,
        sdk_ready_token,
        assembly_ready,
        route_inventory,
        reattachment,
        listener_lease,
        launcher_renewal_started,
        launcher_credential_renewals,
        credential_jobs,
        emergency_credentials,
        emergency_publisher,
        stop_primary,
    } = startup;
    let reattachment_incomplete = !matches!(&reattachment, Ok(true));
    let mut launcher_credential_tasks = Vec::new();
    let served = if reattachment_incomplete {
        // 恢复失败或取消时，已经发布的初始凭据不再续签。
        reattachment.map(|_| ())
    } else {
        if let Some((jobs, lease)) = credential_jobs.as_ref().zip(listener_lease) {
            let initial_delay = credential_jobs::LAUNCHER_RENEWAL_INTERVAL
                .saturating_sub(launcher_renewal_started.elapsed());
            for publish in launcher_credential_renewals {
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
        async {
            let ready = sdk_ready_token.transpose()?;
            // The restored turn can immediately ask for permission. Claim it once
            // after reattachment and plugin startup, before publishing readiness.
            if let Some(resume) = agent_recovery {
                resume.await?;
            }
            if let Some((output, token)) = ready {
                output.publish(address, token)?;
            }
            // The socket is already bound. All fallible preparation, including
            // credential renewal and SDK readiness, must precede confirmation.
            if let Some(backups) = migration_backup {
                super::backup_recovery::confirm_startup(&backups)?;
            }
            if let Some(observer) = route_inventory {
                if !observer.is_closed() {
                    let _ = observer.send(http.route_inventory());
                }
            }
            tracing::debug!(phase = ?LifecyclePhase::Readiness, "Core lifecycle phase entered");
            if let Some(ready) = assembly_ready {
                let _ = ready.send(());
            }
            http.0
                .serve(
                    app,
                    Box::pin(async move {
                        serving_stop.await;
                        stop_primary_on_shutdown.send_replace(true);
                        // 等待已进入系统凭据库的发布。监听还未释放，旧实例不能覆盖新实例的地址凭据。
                        if let Some(publisher) = emergency_credential_task
                            && publisher.await.is_err()
                        {
                            tracing::warn!("plugin emergency credential publisher interrupted");
                        }
                    }),
                )
                .await
        }
        .await
    };
    Ok((served, launcher_credential_tasks))
}

struct ListenerRecovery<'a> {
    data_dir: &'a std::path::Path,
    instance_lock: &'a Arc<std::fs::File>,
    status_file: &'a super::StatusFile,
    backup_status: &'a mut backup_status::BackupStatus,
    recovery_started: Option<Instant>,
    pending: Option<super::builtin_persistence::PendingReattachment>,
    reattachment_readiness: io::Result<()>,
    store: Option<super::SqliteStore>,
}

async fn complete_listener_startup(
    ListenerRecovery {
        data_dir,
        instance_lock,
        status_file,
        backup_status,
        recovery_started,
        pending,
        reattachment_readiness,
        store,
    }: ListenerRecovery<'_>,
    serving_stop: impl Future<Output = ()>,
) -> io::Result<bool> {
    // 监听端口已绑定，恢复路由也已装配。此时记录只读维护可用的耗时。
    backup_status.last_recovery =
        backup_timing::observe(data_dir, recovery_started, instance_lock.clone()).await;
    if let Some(pending) = pending {
        let result = match reattachment_readiness {
            Ok(()) => {
                builtin_reattachment::finish_startup(
                    pending,
                    store.clone(),
                    data_dir.to_path_buf(),
                    backup_status.clone(),
                    instance_lock.clone(),
                    serving_stop,
                )
                .await
            }
            Err(error) => Err(error),
        };
        if matches!(&result, Ok(true)) {
            report_status(status_file, ReasonCode::OperatorMaintenance);
        }
        result
    } else {
        Ok(true)
    }
}

async fn prepare_http_services(
    runtime: &mut super::builtin_runtime::BuiltinRuntime,
    state: &ServerState,
    data_dir: &std::path::Path,
    pending: Option<&super::builtin_persistence::PendingReattachment>,
) -> io::Result<io::Result<()>> {
    let reattachment_readiness = match pending {
        Some(pending) => {
            critical_services::verify_reattachment_target(runtime, state, pending.target()).await
        }
        None => Ok(()),
    };
    LocalService::mount_http_services(runtime, data_dir).await?;
    Ok(reattachment_readiness)
}
