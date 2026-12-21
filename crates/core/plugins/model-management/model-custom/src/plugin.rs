use crate::{
    CatalogDatabase, ProviderManagement, ProviderSnapshot,
    config::{CustomModelConfig, ProviderRegistration},
    discovery::{ActiveModelDiscovery, RefreshReport, RemoteModelsFetcher},
    http::HttpConfig,
    provider_store::DeclaredCandidate,
    replace_provider_snapshots, retire_replaced_discoveries,
};
use configuration_and_feature_flags_contracts::{
    services::{ConfigSchemaRegistry, SettingsProvider, SettingsWriter},
    settings::Document,
};
use cordis_plugin_sdk::{InjectSpec, Plugin, PluginRunContext, Service};
use core_contracts::{
    CustomModelGateway, ErrorCategory, ModelAdapterIdentity, ModelRef, ModelRouteScope,
};
use core_runtime_services::http_server::HttpServerService;
use model_access_contracts::services::{AdapterHandle, AdapterRegistration, LlmRuntime};
use model_providers_contracts::model_defaults::{
    ModelCallDefaults, ModelCallDefaultsFuture, ModelCallDefaultsReader,
};
use std::{
    collections::{BTreeMap, BTreeSet},
    convert::Infallible,
    io,
    sync::{Arc, Mutex, OnceLock},
};

mod factory;
pub use factory::Factory;

type ProjectSettingsLoader =
    dyn Fn(&CustomModels, &ModelRouteScope, &str) -> io::Result<()> + Send + Sync;

pub struct CustomModels {
    published: Mutex<PublishedModels>,
    probe: tokio::sync::Mutex<()>,
    catalog_database: Option<Arc<CatalogDatabase>>,
    provider_settings: Option<Arc<ProviderManagement>>,
    pub(crate) selection_settings: Option<crate::selection_settings::SelectionSettings>,
    project_snapshots: OnceLock<Arc<crate::ProjectModelSnapshots>>,
    project_settings_loader: OnceLock<Box<ProjectSettingsLoader>>,
}

struct PublishedModels {
    active: bool,
    epoch: u64,
    handles: Vec<AdapterHandle>,
    providers: BTreeMap<String, ProviderSnapshot>,
}

impl CustomModels {
    /// Settings publication shared by management, admission and catalog readers.
    pub fn provider_settings(&self) -> Option<Arc<ProviderManagement>> {
        self.provider_settings.clone()
    }

    pub fn try_probe(&self) -> Option<tokio::sync::MutexGuard<'_, ()>> {
        self.probe.try_lock().ok()
    }

    pub fn catalog_database(&self) -> Option<Arc<CatalogDatabase>> {
        self.catalog_database.clone()
    }

    /// 绑定项目模型快照，以便按作用域读取有效的接入配置。
    pub fn bind_project_snapshots(&self, snapshots: Arc<crate::ProjectModelSnapshots>) {
        let _ = self.project_snapshots.set(snapshots);
    }

    pub fn bind_project_settings_loader(
        &self,
        load: impl Fn(&Self, &ModelRouteScope, &str) -> io::Result<()> + Send + Sync + 'static,
    ) -> io::Result<()> {
        self.project_settings_loader
            .set(Box::new(load))
            .map_err(|_| io::Error::other("project Settings loader already configured"))
    }

    pub fn has_project_settings_loader(&self) -> bool {
        self.project_settings_loader.get().is_some()
    }

    pub fn ensure_project_settings(&self, scope: &ModelRouteScope, root: &str) -> io::Result<()> {
        use configuration_and_feature_flags_contracts::settings::SettingsError;
        // A partially written file must not hide a previously accepted catalog.
        // Never mask a missing authorization, unsafe target or storage failure.
        match self.reload_project_settings(scope, root) {
            Err(error)
                if matches!(
                    error
                        .get_ref()
                        .and_then(|e| e.downcast_ref::<SettingsError>()),
                    Some(SettingsError::SourceSyntax(_))
                ) && self
                    .project_snapshots
                    .get()
                    .is_some_and(|snapshots| snapshots.has_snapshot(scope)) =>
            {
                Ok(())
            }
            result => result,
        }
    }

    /// A forced refresh must report failure even when readers have a fallback.
    pub fn reload_project_settings(&self, scope: &ModelRouteScope, root: &str) -> io::Result<()> {
        match self.project_settings_loader.get() {
            Some(load) => load(self, scope, root),
            None => Ok(()),
        }
    }

    /// Explicit default from the same published snapshot as the workspace routes.
    pub fn project_default(
        &self,
        scope: &ModelRouteScope,
    ) -> Result<Option<ModelRef>, ErrorCategory> {
        match self.project_snapshots.get() {
            Some(projects) => Ok(projects.selected_model(scope)?.map(|(model, _)| model)),
            None => Ok(None),
        }
    }

    pub fn resolved_project_default(
        &self,
        catalog: &LlmRuntime,
        scope: &ModelRouteScope,
    ) -> Result<Option<ModelRef>, ErrorCategory> {
        let Some(projects) = self.project_snapshots.get() else {
            return Ok(None);
        };
        Ok(projects.selected_model(scope)?.and_then(|(model, hint)| {
            crate::settings::resolve_published_choice(catalog, Some(scope), model, hint.as_deref())
        }))
    }

    fn output_provider<'a>(
        &self,
        model: &ModelRef,
        scope: Option<&'a ModelRouteScope>,
    ) -> Result<Option<(ProviderSnapshot, Option<&'a ModelRouteScope>)>, ErrorCategory> {
        // 省略接入标识的引用尚未绑定到具体接入，这里没有可查询的键。
        let Some(provider_id) = model.provider_id.as_deref() else {
            return Ok(None);
        };
        if let (Some(projects), Some(scope)) = (self.project_snapshots.get(), scope)
            && let Some(provider) = projects.output_provider(scope, provider_id)?
        {
            return Ok(Some((provider, Some(scope))));
        }
        let published = self
            .published
            .lock()
            .map_err(|_| ErrorCategory::Unavailable)?;
        Ok(published
            .providers
            .get(provider_id)
            .cloned()
            .map(|provider| (provider, None)))
    }

    pub async fn restore_catalogs(&self) {
        if let Some((epoch, discoveries)) = self.active_discoveries() {
            futures_util::future::join_all(discoveries.iter().map(|discovery| {
                discovery
                    .restore_if_pending(|registration| self.update_catalog(registration, epoch))
            }))
            .await;
        }
    }

    async fn refresh_deployment(&self, mode: crate::RefreshMode) -> io::Result<RefreshReport> {
        let Some((epoch, discoveries)) = self.active_discoveries() else {
            return Err(io::Error::other("custom model registration retired"));
        };
        let mut results = RefreshReport::default();
        for chunk in discoveries.chunks(4) {
            results.add(
                futures_util::future::join_all(chunk.iter().map(|discovery| {
                    discovery.refresh(mode, |registration| {
                        self.update_catalog(registration, epoch)
                    })
                }))
                .await,
            );
        }
        Ok(results)
    }

    /// Loads the Settings projection for a trusted project root.
    pub fn load_project_settings(
        &self,
        catalog: &LlmRuntime,
        management: &ProviderManagement,
        scope: &ModelRouteScope,
        stored_root: &str,
        read: impl FnOnce(&std::path::Path) -> io::Result<Option<Document>>,
    ) -> io::Result<()> {
        // Legacy sessions live in a synthetic deployment workspace.
        if stored_root == "." && scope.workspace_id.as_deref() == Some("workspace-local") {
            return Ok(());
        }
        let root = std::path::Path::new(stored_root);
        if !root.is_absolute() {
            return Err(io::Error::other(
                "project Settings require an absolute workspace",
            ));
        }
        let root = root.canonicalize()?;
        if !root.is_dir() {
            return Err(io::Error::other(
                "project Settings require a workspace directory",
            ));
        }
        let snapshots = self
            .project_snapshots
            .get()
            .ok_or_else(|| io::Error::other("project model settings are unavailable"))?;
        snapshots.load(
            catalog,
            scope,
            || read(&root),
            |document, publish| management.publish_project(scope, document, publish),
        )
    }

    pub async fn refresh_catalog_for(&self, scope: Option<&ModelRouteScope>) {
        let _ = self
            .refresh_catalog_with_mode(scope, crate::RefreshMode::Cold)
            .await;
    }

    pub async fn refresh_catalog_with_mode(
        &self,
        scope: Option<&ModelRouteScope>,
        mode: crate::RefreshMode,
    ) -> io::Result<()> {
        // Periodic work schedules the shared deployment once, independently of
        // the number of project scopes.
        let deployment = async {
            if mode == crate::RefreshMode::Periodic && scope.is_some() {
                Ok(RefreshReport::default())
            } else {
                self.refresh_deployment(mode).await
            }
        };
        let project = async {
            if let (Some(projects), Some(scope)) = (self.project_snapshots.get(), scope) {
                projects.refresh(scope.clone(), mode).await
            } else {
                Ok(RefreshReport::default())
            }
        };
        let (user, local) = futures_util::join!(deployment, project);
        user?.finish(local?)
    }

    fn active_discoveries(&self) -> Option<(u64, Vec<Arc<ActiveModelDiscovery>>)> {
        self.published.lock().ok().and_then(|published| {
            published.active.then(|| {
                (
                    published.epoch,
                    published
                        .providers
                        .values()
                        .filter_map(|provider| provider.discovery.clone())
                        .collect::<Vec<_>>(),
                )
            })
        })
    }

    /// Publish the entire new deployment snapshot after the Settings write commits.
    pub fn replace_deployment(
        &self,
        runtime: &LlmRuntime,
        default: Option<core_contracts::ModelRef>,
        registrations: Vec<ProviderRegistration>,
    ) -> io::Result<()> {
        let mut published = self
            .published
            .lock()
            .map_err(|_| io::Error::other("custom model publication lock poisoned"))?;
        if !published.active {
            return Err(io::Error::other("custom model publication has retired"));
        }
        let providers = replace_provider_snapshots(
            registrations,
            &published.providers,
            self.catalog_database.clone(),
            None,
        )?;
        let (registrations, unlisted) = registry_entries(&providers);
        runtime
            .replace_registered_adapters_with_default(
                &mut published.handles,
                registrations,
                &unlisted,
                default,
            )
            .map_err(registration_error)?;
        retire_replaced_discoveries(&published.providers, &providers);
        published.providers = providers;
        published.epoch += 1;
        Ok(())
    }

    pub(super) fn update_catalog(
        &self,
        registration: ProviderRegistration,
        epoch: u64,
    ) -> io::Result<()> {
        let mut published = self
            .published
            .lock()
            .map_err(|_| io::Error::other("custom model registration lock poisoned"))?;
        if !published.active || published.epoch != epoch {
            return Err(io::Error::other("custom model registration has retired"));
        }
        let id = registration.provider_id().to_owned();
        let (info, adapters) = registration.clone().into_parts();
        published
            .handles
            .iter()
            .find(|handle| handle.provider_id() == id)
            .ok_or_else(|| io::Error::other("custom model registration has retired"))?
            .update_catalog(info, adapters)
            .map_err(registration_error)?;
        if let Some(provider) = published.providers.get_mut(&id) {
            provider.registration = registration;
        }
        Ok(())
    }
}

/// Read declarations and active routes from a single custom-model generation.
/// Keep the scope and all projection work inside the publication locks.
pub async fn read_selection_catalog(
    custom: Option<cordis_plugin_sdk::ServiceRef<CustomModels>>,
    scope: Option<ModelRouteScope>,
    assemble: impl FnOnce(
        Option<&ModelRouteScope>,
        BTreeSet<String>,
        BTreeMap<String, (Vec<String>, &'static str)>,
        BTreeMap<String, model_selection_contracts::DeclaredProviderRead>,
    ) -> model_selection_contracts::CatalogRead
    + Send
    + 'static,
) -> io::Result<model_selection_contracts::CatalogRead> {
    tokio::task::spawn_blocking(move || {
        let scope = scope.as_ref();
        let read = |models: Option<&CustomModels>| {
            let management = models.and_then(CustomModels::provider_settings);
            with_catalog_publication(models, management.as_deref(), scope, |ids, declared| {
                let candidates = declared
                    .iter()
                    .map(|(id, entry)| {
                        (
                            id.clone(),
                            (entry.model_ids.clone(), entry.unavailable_reason.code()),
                        )
                    })
                    .collect();
                let declared = declared
                    .into_iter()
                    .map(|(id, entry)| (id, entry.into()))
                    .collect();
                assemble(scope, ids, candidates, declared)
            })
        };
        match custom {
            Some(service) => service
                .call(|models, _| read(Some(models)))
                .map_err(io::Error::other)?,
            None => read(None),
        }
    })
    .await
    .map_err(io::Error::other)?
}

/// Read one published snapshot, independently of any pending network request.
pub async fn read_catalog<T: Send + 'static>(
    custom: Option<Arc<CustomModels>>,
    management: Option<Arc<ProviderManagement>>,
    scope: Option<ModelRouteScope>,
    read: impl FnOnce(
        Option<&ModelRouteScope>,
        BTreeSet<String>,
        BTreeMap<String, DeclaredCandidate>,
    ) -> T
    + Send
    + 'static,
) -> io::Result<T> {
    tokio::task::spawn_blocking(move || {
        let scope = scope.as_ref();
        with_catalog_publication(
            custom.as_deref(),
            management.as_deref(),
            scope,
            |ids, declared| read(scope, ids, declared),
        )
    })
    .await
    .map_err(io::Error::other)?
}

/// Read the catalog while the custom declarations and route registrations agree.
/// Acquire locks in publication order: project snapshot, Settings, then deployment.
pub fn with_catalog_publication<T>(
    custom: Option<&CustomModels>,
    management: Option<&ProviderManagement>,
    scope: Option<&ModelRouteScope>,
    read: impl FnOnce(BTreeSet<String>, BTreeMap<String, DeclaredCandidate>) -> T,
) -> io::Result<T> {
    let with_project_ids = |mut provider_ids: BTreeSet<String>| {
        let with_declarations = |declared: BTreeMap<String, DeclaredCandidate>| {
            let deployment = custom
                .map(|custom| {
                    custom
                        .published
                        .lock()
                        .map_err(|_| io::Error::other("custom model publication lock poisoned"))
                })
                .transpose()?;
            if let Some(deployment) = &deployment {
                provider_ids.extend(deployment.providers.keys().cloned());
            }
            let result = read(provider_ids, declared);
            drop(deployment);
            Ok(result)
        };
        match management {
            Some(management) => management.with_catalog_declarations(scope, with_declarations)?,
            None => with_declarations(BTreeMap::new()),
        }
    };
    match (
        custom.and_then(|custom| custom.project_snapshots.get()),
        scope,
    ) {
        (Some(projects), Some(scope)) => {
            projects.with_catalog_provider_ids(scope, with_project_ids)?
        }
        _ => with_project_ids(BTreeSet::new()),
    }
}

impl ModelCallDefaultsReader for CustomModels {
    fn catalog_fetch_failed(&self, scope: Option<&ModelRouteScope>) -> bool {
        let Ok(ids) = with_catalog_publication(Some(self), None, scope, |ids, _| ids) else {
            return false;
        };
        ids.into_iter().any(|id| {
            let model = ModelRef {
                provider_id: Some(id),
                model_id: String::new(),
            };
            self.output_provider(&model, scope)
                .ok()
                .flatten()
                .and_then(|(provider, _)| provider.discovery)
                .is_some_and(|discovery| discovery.fetch_failed())
        })
    }

    fn get<'a>(
        &'a self,
        model: &'a ModelRef,
        scope: Option<&'a ModelRouteScope>,
        identity: &'a ModelAdapterIdentity,
    ) -> ModelCallDefaultsFuture<'a> {
        Box::pin(async move {
            let Some((provider, binding)) = self.output_provider(model, scope)? else {
                return Ok(Default::default());
            };
            let Some(discovery) = provider.discovery else {
                return Ok(Default::default());
            };
            // The route may have been rebound since the lookup started. Never pair its
            // controls with the configuration of a different adapter.
            let original = provider
                .registration
                .adapters
                .get(&model.model_id)
                .ok_or(ErrorCategory::Unavailable)?
                .identity();
            let mut expected = original.clone();
            if let Some(binding) = binding {
                agent_model_inference_support::scope_adapter_identity(
                    &mut expected,
                    binding,
                    provider.registration.provider_id(),
                );
            }
            if expected != *identity {
                return Err(ErrorCategory::Unavailable);
            }
            // The discovery cache already partitions by scope and stores the original digest.
            discovery.call_defaults(model, &original).await
        })
    }
}

fn registry_entries(
    providers: &BTreeMap<String, ProviderSnapshot>,
) -> (Vec<AdapterRegistration>, Vec<String>) {
    let mut registrations = Vec::new();
    let mut unlisted = Vec::new();
    for (id, provider) in providers {
        if !provider.registration.is_listed() {
            unlisted.push(id.clone());
        }
        registrations.push(provider.registration.clone().into_parts());
    }
    (registrations, unlisted)
}

fn registration_error(category: core_contracts::ErrorCategory) -> io::Error {
    io::Error::other(format!(
        "could not register custom models: {}",
        category.code()
    ))
}

impl Service for CustomModels {
    const NAME: &'static str = "codeagent.model.custom";
}

pub struct CustomModelPlugin;

pub struct CustomModelPluginConfig {
    source: RegistrationSource,
    catalog_database: Option<Arc<CatalogDatabase>>,
    http: Option<HttpConfig>,
}

enum RegistrationSource {
    Static(Vec<ProviderRegistration>),
    Gateway(Arc<RemoteModelsFetcher>),
}

impl From<ProviderRegistration> for CustomModelPluginConfig {
    fn from(registration: ProviderRegistration) -> Self {
        Self::from_registrations(vec![registration])
    }
}

impl CustomModelPluginConfig {
    pub fn from_registrations(registrations: Vec<ProviderRegistration>) -> Self {
        Self {
            source: RegistrationSource::Static(registrations),
            catalog_database: None,
            http: None,
        }
    }

    /// Adds the host-owned state used by the provider management and probe routes.
    pub fn with_http(mut self, http: HttpConfig) -> Self {
        self.http = Some(http);
        self
    }

    pub fn with_catalog_storage(
        mut self,
        storage: Arc<storage_contracts::services::StorageService>,
        database_path: std::path::PathBuf,
    ) -> Self {
        self.catalog_database = Some(Arc::new(CatalogDatabase::new(storage, database_path)));
        self
    }

    pub fn with_discovery(
        config: CustomModelConfig,
        connect: impl FnOnce(&str, &str) -> io::Result<Arc<dyn CustomModelGateway>>,
    ) -> io::Result<Self> {
        let fetcher = RemoteModelsFetcher::new(config, connect)?;
        Ok(Self {
            source: RegistrationSource::Gateway(Arc::new(fetcher)),
            catalog_database: None,
            http: None,
        })
    }
}

impl Plugin for CustomModelPlugin {
    type Config = CustomModelPluginConfig;
    type Input = CustomModelPluginConfig;
    type PrepareError = Infallible;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        CustomModels::NAME
    }

    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Infallible> {
        Ok(config)
    }

    fn inject(&self, _input: &Self::Input) -> InjectSpec {
        InjectSpec::none()
            .require::<LlmRuntime>()
            .optional::<ConfigSchemaRegistry>()
            .optional::<SettingsProvider>()
            .optional::<SettingsWriter>()
            .optional::<HttpServerService>()
    }

    async fn apply(&self, context: PluginRunContext, input: &Self::Input) -> io::Result<()> {
        let runtime = context.get::<LlmRuntime>().map_err(io::Error::other)?;
        let selection_settings = if input
            .http
            .as_ref()
            .is_some_and(|http| http.management.is_some())
        {
            crate::selection_settings::SelectionSettings::bind(&context)?
        } else {
            None
        };
        let catalog_database = input.catalog_database.clone();
        if let Some(database) = &catalog_database {
            let to_close = database.clone();
            context
                .defer("close custom model catalog database", move || async move {
                    to_close.close().await
                })
                .map_err(io::Error::other)?;
            database.ensure_schema().await;
        }
        let providers = match &input.source {
            RegistrationSource::Static(registrations) => {
                let mut prepared = BTreeMap::new();
                let results = futures_util::future::join_all(registrations.iter().cloned().map(
                    |mut registration| {
                        let catalog_database = catalog_database.clone();
                        async move {
                            let Some(fetcher) = registration.discovery.take() else {
                                return Ok::<_, io::Error>(ProviderSnapshot::new(
                                    registration.clone(),
                                    registration,
                                    None,
                                ));
                            };
                            let discovery = Arc::new(ActiveModelDiscovery::new(
                                fetcher,
                                catalog_database,
                                None,
                            ));
                            let effective = discovery.prepare().await?;
                            Ok(ProviderSnapshot::new(
                                registration,
                                effective,
                                Some(discovery),
                            ))
                        }
                    },
                ))
                .await;
                for result in results {
                    let provider = result?;
                    if prepared
                        .insert(provider.registration.provider_id().to_owned(), provider)
                        .is_some()
                    {
                        return Err(io::Error::other("duplicate custom model provider"));
                    }
                }
                prepared
            }
            RegistrationSource::Gateway(fetcher) => {
                let discovery = Arc::new(ActiveModelDiscovery::new(
                    fetcher.clone(),
                    catalog_database.clone(),
                    None,
                ));
                let registration = discovery.prepare().await?;
                [(
                    registration.provider_id().to_owned(),
                    ProviderSnapshot::new(registration.clone(), registration, Some(discovery)),
                )]
                .into()
            }
        };
        let (registrations, unlisted) = registry_entries(&providers);
        let handles = runtime
            .call(|runtime, _| runtime.register_adapters(registrations, &unlisted))
            .map_err(io::Error::other)?
            .map_err(registration_error)?;
        futures_util::future::join_all(providers.values().filter_map(|provider| {
            provider
                .discovery
                .as_ref()
                .map(|discovery| discovery.persist_initial(&provider.registration))
        }))
        .await;
        let service = Arc::new(CustomModels {
            published: Mutex::new(PublishedModels {
                active: true,
                epoch: 0,
                handles,
                providers,
            }),
            probe: tokio::sync::Mutex::new(()),
            catalog_database,
            selection_settings,
            provider_settings: input.http.as_ref().and_then(|http| http.management.clone()),
            project_snapshots: OnceLock::new(),
            project_settings_loader: OnceLock::new(),
        });
        let retired = service.clone();
        context
            .defer_sync("unregister custom model adapters", move || {
                let mut published = retired
                    .published
                    .lock()
                    .unwrap_or_else(|error| error.into_inner());
                published.active = false;
                published.handles.clear();
                retire_replaced_discoveries(&published.providers, &BTreeMap::new());
                published.providers.clear();
                Ok::<_, Infallible>(())
            })
            .map_err(io::Error::other)?;
        let publisher = context.clone();
        context
            .provide(Arc::new(
                model_providers_contracts::services::ProviderAccountNotifications(Arc::new(
                    move |provider, before, after| {
                        crate::account_events::accounts_published(
                            &publisher, provider, before, after,
                        )
                    },
                )),
            ))
            .map_err(io::Error::other)?;
        context.provide(service.clone()).map_err(io::Error::other)?;
        context
            .provide(Arc::new(ModelCallDefaults(service.clone())))
            .map_err(io::Error::other)?;
        if let Some(http) = input.http.clone()
            && let Ok(server) = context.service_snapshot::<HttpServerService>()
        {
            let registrar = server.registrar_for(&context).map_err(io::Error::other)?;
            crate::http::register(
                &context,
                &registrar,
                Arc::new(crate::http::HttpState {
                    custom: service.clone(),
                    catalog: runtime.clone(),
                    context: context.context().clone(),
                    management: http.management,
                    connections: http.connections,
                    workspace: http.workspace,
                    lock_settings: http.lock_settings,
                    project_settings: http.project_settings,
                }),
            )
            .map_err(io::Error::other)?;
        }
        Ok(())
    }
}
