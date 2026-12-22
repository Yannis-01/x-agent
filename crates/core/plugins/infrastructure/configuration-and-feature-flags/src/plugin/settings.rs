use crate::WorkspaceConfigResolver;
use crate::settings::{
    ChangeFuture, ChangeHook, GlobalView, ModelProviderWrite, SettingsEngine, SettingsPaths,
    StartupSettings, storage::SchemaExport,
};
use agent_runtime_activity::{DetachedWritePermit, DetachedWrites};
use agent_runtime_contracts::TurnAdmissionScope;
use configuration_and_feature_flags_contracts::services::{
    BoundWorkspace, ConfigSchemaRegistry, SettingsBackend, SettingsFuture, SettingsProvider,
    SettingsWriter,
    settings_events::{ConfigChanged, ReviewSettingsChange, SettingsChange},
};
use configuration_and_feature_flags_contracts::settings::*;
use cordis_plugin_sdk::ServiceRef;
use cordis_plugin_sdk::{
    EventRouting, GenerationCancellation, InjectSpec, Plugin, PluginRunContext, Service,
};
use core_contracts::ModelRef;
use core_runtime_services::{
    http_server::HttpServerService, public_events::PublicEventMappingService,
};
use model_access_contracts::{ModelSelectionBackend, ModelSelectionError};
use model_selection_contracts::services::ModelSelector;
use std::{convert::Infallible, io, path::PathBuf, sync::Arc, time::Duration};

struct CordisHook(PluginRunContext, std::sync::Weak<SettingsEngine>);
impl ChangeHook for CordisHook {
    fn review(&self, change: SettingsChange) -> ChangeFuture<'_> {
        Box::pin(async move {
            let path = change.path.clone();
            let decision = self
                .0
                .query::<ReviewSettingsChange>(EventRouting::GlobalOnly, change)
                .await
                .map_err(|e| e.to_string())?;
            if let Some(code) = decision {
                return Ok(code);
            }
            if let Some(engine) = self.1.upgrade()
                && engine
                    .expects_change_hook(&path)
                    .await
                    .map_err(|e| e.to_string())?
            {
                return Err("configured ConfigChange handler unavailable".into());
            }
            Ok(0)
        })
    }
}

type ModelLookup = Arc<dyn Fn() -> Option<ServiceRef<ModelSelector>> + Send + Sync>;

struct Services {
    model_lookup: Option<ModelLookup>,
    engine: Arc<SettingsEngine>,
    active: GenerationCancellation,
    activity: DetachedWrites,
    model_writes: std::sync::Mutex<()>,
}

async fn export_schema(
    engine: &SettingsEngine,
    previous: Option<SchemaExport>,
) -> Option<SchemaExport> {
    let status = engine.export_user_schema().await.ok();
    if status != previous {
        match status {
            Some(SchemaExport::Occupied) => {
                agent_telemetry::event!(
                    Warn,
                    "Existing settings.schema.json has no recognized CodeAgent generator marker and was preserved",
                );
                tracing::warn!(
                    "Existing settings.schema.json has no recognized CodeAgent generator marker and was preserved"
                )
            }
            None => {
                agent_telemetry::event!(
                    Warn,
                    "User settings schema export failed and will be retried",
                );
                tracing::warn!("User settings schema export failed and will be retried")
            }
            Some(SchemaExport::Current) => {}
        }
    }
    status
}

async fn watch_schema(
    engine: Arc<SettingsEngine>,
    stop: GenerationCancellation,
) -> tokio::task::JoinHandle<()> {
    // Subscribe before taking the snapshot so a registration during export is retained.
    let mut catalog = engine.catalog_changes();
    let mut status = export_schema(&engine, Some(SchemaExport::Current)).await;
    tokio::spawn(async move {
        loop {
            tokio::select! {
                biased;
                _ = stop.cancelled() => break,
                change = catalog.changed() => if change.is_err() { break },
                _ = tokio::time::sleep(Duration::from_secs(5)), if status != Some(SchemaExport::Current) => {}
            }
            status = export_schema(&engine, status).await;
        }
    })
}

impl Services {
    fn admit(&self) -> Result<DetachedWritePermit, SettingsError> {
        if !self.active.is_cancelled()
            && let Some(ticket) = self.activity.admit()
        {
            return Ok(ticket);
        }
        Err(SettingsError::Unavailable(
            "settings plugin has retired".into(),
        ))
    }
    fn run<'a, T, F, Fut>(&'a self, call: F) -> SettingsFuture<'a, T>
    where
        T: Send + 'static,
        F: FnOnce(Arc<SettingsEngine>) -> Fut + Send + 'static,
        Fut: std::future::Future<Output = Result<T, SettingsError>> + Send + 'static,
    {
        let engine = self.engine.clone();
        Box::pin(async move {
            let permit = self.admit()?;
            tokio::spawn(async move {
                let _permit = permit;
                call(engine).await
            })
            .await
            .map_err(|err| SettingsError::Unavailable(err.to_string()))?
        })
    }
}

/// Read the public user and global configuration without binding a workspace.
pub struct UserGlobalSettings(Arc<Services>);

impl Service for UserGlobalSettings {
    const NAME: &'static str = "codeagent.settings.user-global";
}

impl UserGlobalSettings {
    pub(crate) fn model_selector(&self) -> Option<ServiceRef<ModelSelector>> {
        self.0.model_lookup.as_ref()?()
    }

    pub(crate) async fn patch_global(&self, patch: Document) -> Result<GlobalView, SettingsError> {
        self.0
            .run(move |engine| async move { engine.commit_global(patch).await })
            .await
    }
    pub(crate) async fn patch_project(
        &self,
        binding: WorkspaceBinding,
        patch: Document,
    ) -> Result<Document, SettingsError> {
        self.0
            .run(move |engine| async move { engine.patch_project(binding, patch).await })
            .await
    }

    /// Both HTTP adapters call this on a blocking worker. A resident device can
    /// share the launcher's storage row. Compare only the launcher's visible
    /// preference, never copy a device's private preference into a process event.
    pub fn update_default_model(
        &self,
        selector: &ModelSelector,
        scope: TurnAdmissionScope<'_>,
        requested: Option<&ModelRef>,
    ) -> Result<Option<ModelRef>, ModelSelectionError> {
        let _permit = self
            .0
            .admit()
            .map_err(|_| ModelSelectionError::Unavailable)?;
        let _guard = self
            .0
            .model_writes
            .lock()
            .map_err(|_| ModelSelectionError::Unavailable)?;
        let before = selector.default_preference(TurnAdmissionScope::Launcher)?;
        let committed = selector.update_default(scope, requested)?;
        let visible = match scope {
            TurnAdmissionScope::Launcher => committed.clone(),
            TurnAdmissionScope::Owner(_) => match selector
                .default_preference(TurnAdmissionScope::Launcher)
            {
                Ok(model) => model,
                Err(_) => {
                    // The write already succeeded, so it must not be retried as a failed write.
                    agent_telemetry::event!(
                        Warn,
                        "Could not read the launcher preference after a model change",
                    );
                    tracing::warn!("Could not read the launcher preference after a model change");
                    return Ok(committed);
                }
            },
        };
        if before != visible {
            self.0.engine.notify_model_change(visible);
        }
        Ok(committed)
    }

    /// Returns the public view of user and deployment settings without a workspace binding.
    pub fn read(&self) -> SettingsFuture<'_, Document> {
        Box::pin(async move { self.read_desktop().await.map(GlobalView::into_document) })
    }

    pub(crate) fn read_desktop(&self) -> SettingsFuture<'_, GlobalView> {
        self.0
            .run(|engine| async move { engine.read_user_global().await })
    }
}

/// Trusted model management access, separate from the public user settings view.
pub struct ModelProviderSettings(Arc<Services>);

impl Service for ModelProviderSettings {
    const NAME: &'static str = "codeagent.settings.model-providers";
}

impl ModelProviderSettings {
    /// Transient process inputs, separate from the writable user snapshot.
    pub fn startup_model_layers(&self) -> Result<(Document, Document), SettingsError> {
        let _permit = self.0.admit()?;
        Ok((
            self.0.engine.model_selectors(None)?,
            self.0.engine.model_flags(),
        ))
    }

    /// Only the model and provider selectors of an authorized shared project.
    pub fn project_selectors(
        &self,
        project: &crate::settings::ProjectModelSettings,
    ) -> Result<Document, SettingsError> {
        let _permit = self.0.admit()?;
        self.0.engine.model_selectors(Some(project))
    }

    pub fn user_snapshot(&self) -> Result<Option<Document>, SettingsError> {
        let _permit = self.0.admit()?;
        self.0.engine.user_model_settings()
    }

    /// Read the model inputs for an already authorized project on a blocking worker.
    pub fn project_snapshot(
        &self,
        project: &crate::settings::ProjectModelSettings,
    ) -> Result<Option<Document>, SettingsError> {
        let _permit = self.0.admit()?;
        self.0.engine.project_model_settings(project)
    }

    /// Keep this guard through route publication and reconciliation.
    pub async fn lock_user(&self) -> Result<ModelProviderWrite, SettingsError> {
        self.0.engine.lock_model_providers(self.0.admit()?).await
    }
}

impl SettingsBackend for Services {
    fn bind_workspace(&self, binding: WorkspaceBinding) -> SettingsFuture<'_, BoundWorkspace> {
        self.run(move |engine| async move {
            tokio::task::spawn_blocking(move || {
                let handle = engine.bind_workspace(binding)?;
                Ok(BoundWorkspace::new(handle, move |handle| {
                    engine.close_workspace(handle)
                }))
            })
            .await
            .map_err(|error| SettingsError::Unavailable(error.to_string()))?
        })
    }

    fn register_fields(&self, r: Registration) -> Result<(), SettingsError> {
        let _permit = self.admit()?;
        self.engine.register_fields(r)
    }
    fn read_config<'a>(
        &'a self,
        w: &'a WorkspaceHandle,
        s: Option<ConfigSource>,
    ) -> SettingsFuture<'a, ConfigRead> {
        let w = w.clone();
        self.run(move |e| async move { e.read_config(&w, s).await })
    }
    fn read_config_as<'a>(
        &'a self,
        o: &'a str,
        w: &'a WorkspaceHandle,
        s: Option<ConfigSource>,
    ) -> SettingsFuture<'a, ConfigRead> {
        let (o, w) = (o.to_owned(), w.clone());
        self.run(move |e| async move { e.read_config_as(Some(&o), &w, s).await })
    }
    fn read_user(&self) -> SettingsFuture<'_, ConfigLayer> {
        self.run(|e| async move { e.read_user(None).await })
    }
    fn read_user_as<'a>(&'a self, o: &'a str) -> SettingsFuture<'a, ConfigLayer> {
        let o = o.to_owned();
        self.run(move |e| async move { e.read_user(Some(&o)).await })
    }
    fn write_fields<'a>(
        &'a self,
        w: &'a WorkspaceHandle,
        c: WriteFields,
    ) -> SettingsFuture<'a, WriteResult> {
        let w = w.clone();
        self.run(move |e| async move { e.write_fields(&w, c).await })
    }
    fn write_fields_as<'a>(
        &'a self,
        o: &'a str,
        w: &'a WorkspaceHandle,
        c: WriteFields,
    ) -> SettingsFuture<'a, WriteResult> {
        let (o, w) = (o.to_owned(), w.clone());
        self.run(move |e| async move { e.write_scoped(Some(o), &w, c).await })
    }
    fn write_user(
        &self,
        mutation: SettingsMutation,
        expected_hash: Option<LayerHash>,
    ) -> SettingsFuture<'_, WriteResult> {
        self.run(move |e| async move { e.write_user(mutation, expected_hash).await })
    }
    fn write_user_as<'a>(
        &'a self,
        o: &'a str,
        mutation: SettingsMutation,
        expected_hash: Option<LayerHash>,
    ) -> SettingsFuture<'a, WriteResult> {
        let o = o.to_owned();
        self.run(
            move |e| async move { e.write_user_scoped(Some(o), mutation, expected_hash).await },
        )
    }
    fn apply_mutation<'a>(
        &'a self,
        w: &'a WorkspaceHandle,
        source: WritableSource,
        mutation: SettingsMutation,
    ) -> SettingsFuture<'a, WriteResult> {
        let w = w.clone();
        self.run(move |e| async move { e.apply_mutation(&w, source, mutation).await })
    }
    fn apply_mutation_as<'a>(
        &'a self,
        o: &'a str,
        w: &'a WorkspaceHandle,
        source: WritableSource,
        mutation: SettingsMutation,
    ) -> SettingsFuture<'a, WriteResult> {
        let (o, w) = (o.to_owned(), w.clone());
        self.run(
            move |e| async move { e.apply_mutation_scoped(Some(o), &w, source, mutation).await },
        )
    }
}

/// Mounted once per Core. Workspace identity is an input to the published services.
#[derive(Default)]
pub struct SettingsPlugin {
    model_lookup: Option<ModelLookup>,
    workspace_resolver: Option<WorkspaceConfigResolver>,
    user_settings_dir: Option<PathBuf>,
    startup: StartupSettings,
}

/// Preserve the unit-style mount for hosts supplying their own SettingsPaths.
#[allow(non_upper_case_globals)]
pub const SettingsPlugin: SettingsPlugin = SettingsPlugin {
    model_lookup: None,
    workspace_resolver: None,
    user_settings_dir: None,
    startup: StartupSettings {
        enabled_sources: None,
        flag_document: None,
    },
};

impl SettingsPlugin {
    /// The host mounts model selection after sessions, which already depend on Settings.
    /// Resolve it per request so its arrival cannot restart Settings and all its consumers.
    pub fn with_model_lookup(
        mut self,
        lookup: impl Fn() -> Option<ServiceRef<ModelSelector>> + Send + Sync + 'static,
    ) -> Self {
        self.model_lookup = Some(Arc::new(lookup));
        self
    }

    /// Resolve project selectors using the host's authenticated workspace inventory.
    pub fn with_workspace_resolver(mut self, resolver: WorkspaceConfigResolver) -> Self {
        self.workspace_resolver = Some(resolver);
        self
    }

    /// Override only the user settings.json location when using the host environment.
    pub fn with_user_settings_dir(dir: Option<PathBuf>) -> Self {
        Self {
            user_settings_dir: dir,
            ..Self::default()
        }
    }

    /// Apply process-wide source restrictions and in-memory settings to this mount.
    pub fn with_startup_settings(mut self, settings: StartupSettings) -> Self {
        self.startup = settings;
        self
    }
}
impl Plugin for SettingsPlugin {
    /// Explicit paths override the process environment for this plugin instance.
    type Config = Option<SettingsPaths>;
    /// Cordis keeps the field catalog and workspace bindings across restarts of this instance.
    type Input = Arc<SettingsEngine>;
    type PrepareError = SettingsError;
    type ApplyError = io::Error;
    fn name(&self) -> &str {
        SettingsProvider::NAME
    }
    fn prepare(&self, paths: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        let engine = SettingsEngine::for_plugin(
            paths,
            self.user_settings_dir.as_deref(),
            self.startup.clone(),
        )?;
        Ok(Arc::new(engine))
    }
    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none()
            .optional::<HttpServerService>()
            .optional::<PublicEventMappingService>()
    }
    async fn apply(
        &self,
        ctx: PluginRunContext,
        engine: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        let model_lookup = self.model_lookup.clone().or_else(|| {
            // The selector mounts later and consumes Settings. Resolve it on
            // each preference request without remounting the settings service.
            let root = ctx.context().clone().root();
            Some(Arc::new(move || root.get::<ModelSelector>().ok()))
        });
        let services = Arc::new(Services {
            model_lookup,
            engine: engine.clone(),
            active: ctx.cancellation(),
            activity: DetachedWrites::default(),
            model_writes: Default::default(),
        });
        let user_settings = Arc::new(UserGlobalSettings(services.clone()));
        ctx.provide(Arc::new(ConfigSchemaRegistry::new(services.clone())))
            .map_err(io::Error::other)?;
        ctx.provide(Arc::new(SettingsProvider::new(services.clone())))
            .map_err(io::Error::other)?;
        ctx.provide(Arc::new(SettingsWriter::new(services.clone())))
            .map_err(io::Error::other)?;
        super::remote_settings::mount(&ctx)?;
        ctx.provide(user_settings.clone())
            .map_err(io::Error::other)?;
        ctx.provide(Arc::new(ModelProviderSettings(services.clone())))
            .map_err(io::Error::other)?;
        if let Ok(http) = ctx.service_snapshot::<HttpServerService>() {
            let registrar = http.registrar_for(&ctx).map_err(io::Error::other)?;
            crate::http::global_config::register(&ctx, &registrar, user_settings.clone())?;
            crate::http::workspace_config::register(
                &ctx,
                &registrar,
                user_settings.clone(),
                self.workspace_resolver.clone(),
            )?;
        }
        let mut notices = engine.subscribe();
        let watcher = engine.clone();
        let lease = engine.watch_lease();
        let stop = ctx.cancellation();
        if engine.initialize_user_settings().await.is_err() {
            agent_telemetry::event!(Warn, "User settings file initialization failed");
            tracing::warn!("User settings file initialization failed");
        }
        // Establish the baseline before the first external file change.
        let _ = engine.poll_global().await;
        let public_events = super::public_events::mount(&ctx, engine, user_settings)?;
        let schema_watch = watch_schema(engine.clone(), ctx.cancellation()).await;
        let hook: Arc<dyn ChangeHook> = Arc::new(CordisHook(ctx.clone(), Arc::downgrade(engine)));
        engine.set_change_hook(Some(hook.clone()));
        let preferences = engine.clone();
        let stop_preferences = ctx.cancellation();
        let global_watch = tokio::spawn(async move {
            let period = Duration::from_secs(1);
            let mut interval =
                tokio::time::interval_at(tokio::time::Instant::now() + period, period);
            interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                tokio::select! {
                    biased;
                    _ = stop_preferences.cancelled() => break,
                    _ = interval.tick() => { let _ = preferences.poll_global().await; }
                }
            }
        });
        let watch = tokio::spawn(async move {
            let _lease = lease;
            let mut reviews = tokio::task::JoinSet::new();
            let mut interval = tokio::time::interval(Duration::from_millis(500));
            interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                tokio::select! {
                    biased;
                    _=stop.cancelled()=>break,
                    _=reviews.join_next(), if !reviews.is_empty()=>{},
                    _=interval.tick()=>{let _=watcher.schedule_reviews(false, &mut reviews).await;}
                }
            }
            reviews.shutdown().await;
        });
        let events = ctx.clone();
        let notify = tokio::spawn(async move {
            loop {
                tokio::select! {
                    biased;
                    _=events.cancelled()=>break,
                    Some(change) = notices.recv() => {
                        let _ = events.notify_serial::<ConfigChanged>(EventRouting::GlobalOnly, change).await;
                    }
                }
            }
        });
        let retiring_engine = engine.clone();
        let retiring_hook = hook.clone();
        let registered = ctx.defer(
            "stop settings watchers and drain writes",
            move || async move {
                services.activity.close_and_drain().await;
                let _ = watch.await;
                let _ = global_watch.await;
                let _ = schema_watch.await;
                if let Some(task) = public_events {
                    let _ = task.await;
                }
                notify.abort();
                let _ = notify.await;
                retiring_engine.remove_change_hook(&retiring_hook);
                Ok::<_, Infallible>(())
            },
        );
        if let Err(closed) = registered {
            engine.remove_change_hook(&hook);
            return Err(io::Error::other(closed));
        }
        Ok(())
    }
}
