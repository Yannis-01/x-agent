use agent_runtime_activity::{DetachedWritePermit, DetachedWrites};
use agent_runtime_contracts::TurnAdmissionScope;
use cordis_plugin_sdk::{GenerationCancellation, InjectSpec, Plugin, PluginRunContext, Service};
use core_contracts::{ModelRef, ModelRole, ModelRouteScope, SessionId};
use core_runtime_services::http_server::HttpServerService;
use model_access_contracts::{
    ModelSelectionBackend, ModelSelectionCatalog, ModelSelectionError, ModelSelectionStore,
    SessionModelChoice, SessionSelectionSource,
};
use model_selection_contracts::services::ModelSelector;
use model_selection_contracts::{
    SessionModelRequest, TranscriptModelError, TranscriptModelSelect, TranscriptModelSelection,
    TranscriptModelSelector, TranscriptModelWrite, TranscriptModelWriter,
};
use std::{collections::BTreeMap, convert::Infallible, future::Future, io, pin::Pin, sync::Arc};

use crate::TranscriptModelStore;
use crate::http::{
    CatalogReader, CatalogScopeResolver, DefaultModelUpdater, HttpState, ProvidersReadCheck,
    RefreshPublisher, SessionScopeResolver,
};

mod factory;
mod session_hooks;
pub use factory::Factory;

type DefaultNameReader =
    dyn Fn(&ModelRef) -> Result<Option<String>, ModelSelectionError> + Send + Sync;
type NamedDefaultWriter = dyn Fn(TurnAdmissionScope<'_>, Option<&ModelRef>, Option<&str>) -> Result<(), ModelSelectionError>
    + Send
    + Sync;

struct NamedDefaults {
    name: Box<DefaultNameReader>,
    write: Box<NamedDefaultWriter>,
}

type DisplayNames = BTreeMap<String, BTreeMap<String, String>>;
type DisplayNameSnapshot =
    dyn Fn(&ModelRouteScope) -> Result<DisplayNames, ModelSelectionError> + Send + Sync;
type NamedSessionWriter = dyn Fn(
        &str,
        TurnAdmissionScope<'_>,
        &ModelRef,
        Option<&ModelRef>,
        SessionSelectionSource<'_>,
        &DisplayNames,
    ) -> Result<(), ModelSelectionError>
    + Send
    + Sync;

struct NamedSwitchHistory {
    names: Box<DisplayNameSnapshot>,
    write: Box<NamedSessionWriter>,
}

type ModelResolver = dyn Fn(Option<&ModelRouteScope>, ModelRef) -> Option<ModelRef> + Send + Sync;
type ProjectDefault =
    dyn Fn(&ModelRouteScope) -> Result<Option<ModelRef>, ModelSelectionError> + Send + Sync;
type CatalogFallback = dyn Fn(Option<&ModelRouteScope>) -> Option<ModelRef> + Send + Sync;

#[derive(Clone)]
pub struct SelectionConfig {
    store: Arc<dyn ModelSelectionStore>,
    catalog: Arc<dyn ModelSelectionCatalog>,
    transcript_models: Option<TranscriptModelStore>,
    catalog_fallback: Option<Arc<CatalogFallback>>,
    project_default: Option<Arc<ProjectDefault>>,
    named_defaults: Option<Arc<NamedDefaults>>,
    named_switch_history: Option<Arc<NamedSwitchHistory>>,
    model_resolver: Option<Arc<ModelResolver>>,
    session_scope: Option<SessionScopeResolver>,
    transcript_scope: Option<crate::TranscriptScopeResolver>,
    catalog_reader: Option<CatalogReader>,
    scope_resolver: Option<CatalogScopeResolver>,
    refresh_publisher: Option<RefreshPublisher>,
    providers_read: Option<ProvidersReadCheck>,
    default_model_updater: Option<DefaultModelUpdater>,
}

impl SelectionConfig {
    pub fn new(
        store: Arc<dyn ModelSelectionStore>,
        catalog: Arc<dyn ModelSelectionCatalog>,
    ) -> Self {
        Self {
            store,
            catalog,
            transcript_models: None,
            catalog_fallback: None,
            project_default: None,
            named_defaults: None,
            named_switch_history: None,
            model_resolver: None,
            session_scope: None,
            transcript_scope: None,
            catalog_reader: None,
            scope_resolver: None,
            refresh_publisher: None,
            providers_read: None,
            default_model_updater: None,
        }
    }

    /// 使用宿主已发布的模型目录补齐省略的接入标识。
    pub fn with_model_resolver(mut self, resolver: Arc<ModelResolver>) -> Self {
        self.model_resolver = Some(resolver);
        self
    }

    /// 接入主库中的会话选模存储。
    pub fn with_transcript_models(mut self, store: TranscriptModelStore) -> Self {
        self.transcript_models = Some(store);
        self
    }

    /// Read the explicit default for the authorized workspace without changing personal preferences.
    pub fn with_project_default(
        mut self,
        read: impl Fn(&ModelRouteScope) -> Result<Option<ModelRef>, ModelSelectionError>
        + Send
        + Sync
        + 'static,
    ) -> Self {
        self.project_default = Some(Arc::new(read));
        self
    }

    /// 为未选模的会话注入目录兜底。
    pub fn with_catalog_fallback(mut self, fallback: Arc<CatalogFallback>) -> Self {
        self.catalog_fallback = Some(fallback);
        self
    }

    /// 注入作用域内模型名称的读取方式，以及记录切换和名称的写入方式。
    pub fn with_named_switch_history(
        mut self,
        names: impl Fn(&ModelRouteScope) -> Result<DisplayNames, ModelSelectionError>
        + Send
        + Sync
        + 'static,
        write: impl Fn(
            &str,
            TurnAdmissionScope<'_>,
            &ModelRef,
            Option<&ModelRef>,
            SessionSelectionSource<'_>,
            &DisplayNames,
        ) -> Result<(), ModelSelectionError>
        + Send
        + Sync
        + 'static,
    ) -> Self {
        self.named_switch_history = Some(Arc::new(NamedSwitchHistory {
            names: Box::new(names),
            write: Box::new(write),
        }));
        self
    }

    /// 注入查询模型显示名和保存带名称个人默认值的实现。
    pub fn with_named_defaults(
        mut self,
        name: impl Fn(&ModelRef) -> Result<Option<String>, ModelSelectionError> + Send + Sync + 'static,
        write: impl Fn(
            TurnAdmissionScope<'_>,
            Option<&ModelRef>,
            Option<&str>,
        ) -> Result<(), ModelSelectionError>
        + Send
        + Sync
        + 'static,
    ) -> Self {
        self.named_defaults = Some(Arc::new(NamedDefaults {
            name: Box::new(name),
            write: Box::new(write),
        }));
        self
    }

    /// 注入会话作用域解析：先核验会话归属，再加载项目模型设置。
    pub fn with_transcript_scope(mut self, resolver: crate::TranscriptScopeResolver) -> Self {
        self.transcript_scope = Some(resolver);
        self
    }

    pub fn with_session_scope(mut self, resolver: SessionScopeResolver) -> Self {
        self.session_scope = Some(resolver);
        self
    }

    /// 注入宿主的目录发布读取；插件负责投影与社区贡献合并。
    pub fn with_catalog_reader(mut self, reader: CatalogReader) -> Self {
        self.catalog_reader = Some(reader);
        self
    }

    /// 注入目录作用域解析（含桌面安装目录与启动器目录规则）。
    pub fn with_catalog_scope_resolver(mut self, resolver: CatalogScopeResolver) -> Self {
        self.scope_resolver = Some(resolver);
        self
    }

    /// 注入目录强制刷新后的 SSE 事件发布。
    pub fn with_refresh_publisher(mut self, publisher: RefreshPublisher) -> Self {
        self.refresh_publisher = Some(publisher);
        self
    }

    /// 注入 `providers:read` 令牌检查，用于保持写接口的响应语义。
    pub fn with_providers_read_check(mut self, check: ProvidersReadCheck) -> Self {
        self.providers_read = Some(check);
        self
    }

    /// 仅用于 HTTP 写入口。宿主可协调配置通知，并通过传入的选择器提交一次写入。
    pub fn with_default_model_updater(mut self, update: DefaultModelUpdater) -> Self {
        self.default_model_updater = Some(update);
        self
    }
}

pub struct ModelSelectionPlugin;

impl Plugin for ModelSelectionPlugin {
    type Config = SelectionConfig;
    type Input = SelectionConfig;
    type PrepareError = Infallible;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        ModelSelector::NAME
    }

    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(config)
    }

    fn inject(&self, _config: &Self::Input) -> InjectSpec {
        InjectSpec::none().optional::<HttpServerService>()
    }

    async fn apply(
        &self,
        context: PluginRunContext,
        config: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        let writes = DetachedWrites::default();
        let retiring = writes.clone();
        context
            .defer("drain model selection writes", move || async move {
                retiring.close_and_drain().await;
                Ok::<_, Infallible>(())
            })
            .map_err(io::Error::other)?;
        let selection = Selection {
            config: config.clone(),
            generation: context.cancellation(),
            writes,
        };
        let mut selector = ModelSelector::new(selection.clone()).with_default_update(Box::new(
            move |scope, model| selection.update_default(scope, model),
        ));
        if let Some(fallback) = &config.catalog_fallback {
            let fallback = fallback.clone();
            selector = selector.with_catalog_fallback(Box::new(move |routes| fallback(routes)));
        }
        let selector = Arc::new(selector);
        context
            .provide(selector.clone())
            .map_err(io::Error::other)?;
        let mut transcript_selector = None;
        if let Some(store) = &config.transcript_models {
            context
                .provide(Arc::new(store.clone()))
                .map_err(io::Error::other)?;
            let transcript = Arc::new(TranscriptSelection {
                store: store.clone(),
                catalog: config.catalog.clone(),
                named_defaults: config.named_defaults.clone(),
                model_resolver: config.model_resolver.clone(),
                selector: selector.clone(),
                generation: context.cancellation(),
            });
            session_hooks::mount(&context, &transcript).map_err(io::Error::other)?;
            context
                .provide(Arc::new(TranscriptModelSelection(Arc::new(store.clone()))))
                .map_err(io::Error::other)?;
            let selector = Arc::new(TranscriptModelSelector(transcript.clone()));
            context
                .provide(Arc::new(TranscriptModelWriter(transcript)))
                .map_err(io::Error::other)?;
            context
                .provide(selector.clone())
                .map_err(io::Error::other)?;
            transcript_selector = Some(selector);
        }
        if let Ok(server) = context.service_snapshot::<HttpServerService>() {
            let registrar = server.registrar_for(&context).map_err(io::Error::other)?;
            crate::http::register(
                &context,
                &registrar,
                Arc::new(HttpState {
                    selector: selector.clone(),
                    transcript: transcript_selector,
                    store: config.store.clone(),
                    catalog: config.catalog.clone(),
                    context: context.context().clone().root(),
                    session_scope: config.session_scope.clone(),
                    transcript_scope: config.transcript_scope.clone(),
                    catalog_reader: config.catalog_reader.clone(),
                    scope_resolver: config.scope_resolver.clone(),
                    refresh: config.refresh_publisher.clone(),
                    providers_read: config.providers_read.clone(),
                    default_model_updater: config.default_model_updater.clone(),
                }),
            )
            .map_err(io::Error::other)?;
        }
        Ok(())
    }
}

struct TranscriptSelection {
    store: TranscriptModelStore,
    catalog: Arc<dyn ModelSelectionCatalog>,
    named_defaults: Option<Arc<NamedDefaults>>,
    model_resolver: Option<Arc<ModelResolver>>,
    selector: Arc<ModelSelector>,
    generation: GenerationCancellation,
}

impl TranscriptSelection {
    fn model_name(&self, model: &ModelRef) -> Result<Option<String>, TranscriptModelError> {
        self.named_defaults.as_ref().map_or(Ok(None), |names| {
            (names.name)(model).map_err(|_| TranscriptModelError::Unavailable)
        })
    }

    async fn resolve_initial_model(
        &self,
        routes: Option<ModelRouteScope>,
        use_catalog_fallback: bool,
    ) -> Result<ModelRef, ModelSelectionError> {
        let selector = self.selector.clone();
        tokio::task::spawn_blocking(move || {
            let scope = routes
                .as_ref()
                .map_or(TurnAdmissionScope::Launcher, |routes| {
                    TurnAdmissionScope::Owner(&routes.owner_id)
                });
            // 读取可回退到目录中的文本模型。显式恢复只接受已配置的默认模型。
            match (use_catalog_fallback, routes.as_ref()) {
                (true, routes) => selector.initial_model_with_fallback(scope, routes),
                (false, Some(routes)) => selector.initial_model_for(scope, routes),
                (false, None) => selector.initial_model(scope),
            }
        })
        .await
        .map_err(|_| ModelSelectionError::Unavailable)?
    }
}

impl TranscriptModelSelect for TranscriptSelection {
    fn select<'a>(
        &'a self,
        session_id: &'a SessionId,
        routes: Option<ModelRouteScope>,
        request: SessionModelRequest,
    ) -> Pin<Box<dyn Future<Output = Result<ModelRef, ModelSelectionError>> + Send + 'a>> {
        Box::pin(async move {
            if self.generation.is_cancelled() {
                return Err(ModelSelectionError::Unavailable);
            }
            let session = self
                .store
                .session(session_id)
                .await
                .map_err(transcript_error)?;
            let model = match request {
                SessionModelRequest::Read => {
                    return match session.get().await.map_err(transcript_error)? {
                        Some(model) => Ok(model),
                        None => self.resolve_initial_model(routes, true).await,
                    };
                }
                SessionModelRequest::Set(model) => self
                    .model_resolver
                    .as_ref()
                    .and_then(|resolve| resolve(routes.as_ref(), model))
                    .ok_or(ModelSelectionError::ModelUnavailable)?,
                SessionModelRequest::RestoreDefault => {
                    self.resolve_initial_model(routes, false).await?
                }
            };
            let name = self.model_name(&model).map_err(transcript_error)?;
            session.set(&model, name).await.map_err(transcript_error)?;
            Ok(model)
        })
    }
}

fn transcript_error(error: TranscriptModelError) -> ModelSelectionError {
    match error {
        TranscriptModelError::SessionNotFound => ModelSelectionError::SessionNotFound,
        TranscriptModelError::Unavailable => ModelSelectionError::Unavailable,
    }
}

impl TranscriptModelWrite for TranscriptSelection {
    fn initial_model(
        &self,
        routes: Option<ModelRouteScope>,
    ) -> Pin<Box<dyn Future<Output = Result<ModelRef, ModelSelectionError>> + Send + '_>> {
        Box::pin(self.resolve_initial_model(routes, true))
    }

    fn validate(
        &self,
        routes: Option<&ModelRouteScope>,
        model: &ModelRef,
    ) -> Result<(), ModelSelectionError> {
        if self.generation.is_cancelled() {
            return Err(ModelSelectionError::Unavailable);
        }
        let available = match routes {
            Some(routes) => self.catalog.is_available_for(routes, model),
            None => self.catalog.is_available(model),
        };
        available
            .then_some(())
            .ok_or(ModelSelectionError::ModelUnavailable)
    }

    fn set<'a>(
        &'a self,
        session_id: &'a SessionId,
        model: &'a ModelRef,
    ) -> Pin<Box<dyn Future<Output = Result<(), TranscriptModelError>> + Send + 'a>> {
        Box::pin(async move {
            if self.generation.is_cancelled() {
                return Err(TranscriptModelError::Unavailable);
            }
            let name = self.model_name(model)?;
            self.store.session(session_id).await?.set(model, name).await
        })
    }

    fn initialize<'a>(
        &'a self,
        session_id: &'a SessionId,
        model: &'a ModelRef,
    ) -> Pin<Box<dyn Future<Output = Result<(), TranscriptModelError>> + Send + 'a>> {
        Box::pin(async move {
            if self.generation.is_cancelled() {
                return Err(TranscriptModelError::Unavailable);
            }
            let name = self.model_name(model)?;
            self.store
                .session(session_id)
                .await?
                .initialize(model, name)
                .await
        })
    }
}

#[derive(Clone)]
struct Selection {
    config: SelectionConfig,
    generation: GenerationCancellation,
    writes: DetachedWrites,
}

impl Selection {
    fn resolve_reference(
        &self,
        routes: Option<&ModelRouteScope>,
        model: &ModelRef,
    ) -> Result<ModelRef, ModelSelectionError> {
        if model.provider_id.is_some() {
            return Ok(model.clone());
        }
        self.config
            .model_resolver
            .as_ref()
            .and_then(|resolve| resolve(routes, model.clone()))
            .ok_or(ModelSelectionError::ModelUnavailable)
    }

    fn admit_write(&self) -> Result<DetachedWritePermit, ModelSelectionError> {
        let permit = self
            .writes
            .admit()
            .ok_or(ModelSelectionError::Unavailable)?;
        self.require_active()?;
        Ok(permit)
    }

    fn require_active(&self) -> Result<(), ModelSelectionError> {
        if self.generation.is_cancelled() {
            return Err(ModelSelectionError::Unavailable);
        }
        Ok(())
    }

    fn commit_session_choice(
        &self,
        session_id: &str,
        scope: TurnAdmissionScope<'_>,
        routes: &ModelRouteScope,
        model: &ModelRef,
        previous_default: Option<&ModelRef>,
        source: SessionSelectionSource<'_>,
    ) -> Result<(), ModelSelectionError> {
        let history = self
            .config
            .named_switch_history
            .as_ref()
            .filter(|_| matches!(source, SessionSelectionSource::Manual));
        // Settings publication takes its lock before replacing the catalog.
        let names = history.map(|history| (history.names)(routes)).transpose()?;
        self.config.catalog.commit_if_available_for(
            routes,
            model,
            Box::new(|| {
                let _permit = self.admit_write()?;
                if let (Some(history), Some(names)) = (history, names.as_ref()) {
                    return (history.write)(
                        session_id,
                        scope,
                        model,
                        previous_default,
                        source,
                        names,
                    );
                }
                self.config
                    .store
                    .write_session(session_id, scope, model, previous_default, source)
            }),
        )
    }
}

impl ModelSelectionBackend for Selection {
    fn current(
        &self,
        session_id: &str,
        scope: TurnAdmissionScope<'_>,
    ) -> Result<SessionModelChoice, ModelSelectionError> {
        self.require_active()?;
        let stored = self.config.store.read_session(session_id, scope)?;
        let revision = stored.as_ref().map(|selection| selection.revision);
        let stored = stored.map(|selection| selection.model);
        // 旧会话的缺省读值仍取部署默认，个人偏好只在创建时读取。
        let model = match &stored {
            Some(model) => model.clone(),
            None => {
                let routes = self.config.store.session_scope(session_id, scope)?;
                self.configured_default(&routes)?
                    .ok_or(ModelSelectionError::ModelUnavailable)?
            }
        };
        Ok(SessionModelChoice {
            model,
            stored,
            revision,
        })
    }

    fn select_for_session(
        &self,
        session_id: &str,
        scope: TurnAdmissionScope<'_>,
        model: &ModelRef,
    ) -> Result<(), ModelSelectionError> {
        self.require_active()?;
        // 先查会话归属，目录失败时也不会向其他主体泄露模型信息。
        let routes = self.config.store.session_scope(session_id, scope)?;
        let model = self.resolve_reference(Some(&routes), model)?;
        let deployment_default = self.configured_default(&routes)?;
        self.commit_session_choice(
            session_id,
            scope,
            &routes,
            &model,
            deployment_default.as_ref(),
            SessionSelectionSource::Manual,
        )
    }

    fn restore_default(
        &self,
        session_id: &str,
        scope: TurnAdmissionScope<'_>,
    ) -> Result<ModelRef, ModelSelectionError> {
        self.require_active()?;
        let routes = self.config.store.session_scope(session_id, scope)?;
        let personal = self.config.store.read_default(scope)?;
        let deployment = self.configured_default(&routes)?;
        let model = personal
            .as_ref()
            .or(deployment.as_ref())
            .ok_or(ModelSelectionError::ModelUnavailable)?;
        self.commit_session_choice(
            session_id,
            scope,
            &routes,
            model,
            deployment.as_ref(),
            SessionSelectionSource::RestoreDefault {
                expected_personal: personal.as_ref(),
            },
        )?;
        Ok(model.clone())
    }

    fn resolve_role(
        &self,
        role: ModelRole,
        session_id: Option<&str>,
        scope: Option<TurnAdmissionScope<'_>>,
    ) -> Result<ModelRef, ModelSelectionError> {
        self.require_active()?;
        let scope = scope.unwrap_or(TurnAdmissionScope::Launcher);
        let (routes, stored) = match (session_id, scope) {
            (Some(session), _) => (
                Some(self.config.store.session_scope(session, scope)?),
                self.config.store.read_session(session, scope)?,
            ),
            (None, TurnAdmissionScope::Owner(owner)) => {
                (Some(ModelRouteScope::new(owner, None)), None)
            }
            (None, TurnAdmissionScope::Launcher) => (None, None),
        };
        let catalog = &self.config.catalog;
        if role == ModelRole::Small {
            let current = match (stored, routes.as_ref()) {
                (Some(selection), _) => Some(selection.model),
                (None, Some(routes)) => self.configured_default(routes)?,
                (None, None) => catalog.deployment_default_snapshot(),
            }
            .ok_or(ModelSelectionError::ModelUnavailable)?;
            let current = self.resolve_reference(routes.as_ref(), &current)?;
            if let Some(provider) = current.provider_id.as_deref()
                && let Some(small) = catalog.role_model(routes.as_ref(), Some(provider), role)
            {
                return Ok(small);
            }
            let available = match routes.as_ref() {
                Some(routes) => catalog.is_available_for(routes, &current),
                None => catalog.is_available(&current),
            };
            return available
                .then_some(current)
                .ok_or(ModelSelectionError::ModelUnavailable);
        }

        // 已存选择省略接入（`None`）时按角色解析：不带偏好接入，行为与未存一致。
        let preferred_provider = stored
            .as_ref()
            .and_then(|stored| stored.model.provider_id.as_deref());
        catalog
            .role_model(routes.as_ref(), preferred_provider, role)
            .ok_or(ModelSelectionError::ModelUnavailable)
    }

    fn default_preference(
        &self,
        scope: TurnAdmissionScope<'_>,
    ) -> Result<Option<ModelRef>, ModelSelectionError> {
        self.require_active()?;
        self.config.store.read_default(scope)
    }

    fn set_default(
        &self,
        scope: TurnAdmissionScope<'_>,
        model: Option<&ModelRef>,
    ) -> Result<(), ModelSelectionError> {
        self.update_default(scope, model).map(drop)
    }

    fn initial_model(
        &self,
        scope: TurnAdmissionScope<'_>,
    ) -> Result<ModelRef, ModelSelectionError> {
        self.require_active()?;
        if let Some(model) = self.config.store.read_default(scope)?
            && self.config.catalog.is_available(&model)
        {
            return Ok(model);
        }
        self.config
            .catalog
            .deployment_default_snapshot()
            .filter(|model| self.config.catalog.is_available(model))
            .ok_or(ModelSelectionError::ModelUnavailable)
    }

    fn initial_model_for(
        &self,
        scope: TurnAdmissionScope<'_>,
        routes: &ModelRouteScope,
    ) -> Result<ModelRef, ModelSelectionError> {
        self.require_active()?;
        if let Some(model) = self.config.store.read_default(scope)?
            && self.config.catalog.is_available_for(routes, &model)
        {
            return Ok(model);
        }
        self.configured_default(routes)?
            .filter(|model| self.config.catalog.is_available_for(routes, model))
            .ok_or(ModelSelectionError::ModelUnavailable)
    }
}

impl Selection {
    fn configured_default(
        &self,
        routes: &ModelRouteScope,
    ) -> Result<Option<ModelRef>, ModelSelectionError> {
        if routes.workspace_id.is_some()
            && let Some(read) = &self.config.project_default
            && let Some(model) = read(routes)?
            && self.config.catalog.is_available_for(routes, &model)
        {
            return Ok(Some(model));
        }
        Ok(self.config.catalog.deployment_default_for(routes))
    }

    fn update_default(
        &self,
        scope: TurnAdmissionScope<'_>,
        model: Option<&ModelRef>,
    ) -> Result<Option<ModelRef>, ModelSelectionError> {
        self.require_active()?;
        let routes = match scope {
            TurnAdmissionScope::Owner(owner) => Some(ModelRouteScope::new(owner, None)),
            TurnAdmissionScope::Launcher => None,
        };
        let resolved = model
            .map(|model| self.resolve_reference(routes.as_ref(), model))
            .transpose()?;
        let model = resolved.as_ref();
        // Settings publication takes its lock before replacing routes.
        let name = match (&self.config.named_defaults, model) {
            (Some(defaults), Some(model)) => (defaults.name)(model)?,
            _ => None,
        };
        let commit = || {
            let _permit = self.admit_write()?;
            match &self.config.named_defaults {
                Some(defaults) => (defaults.write)(scope, model, name.as_deref()),
                None => self.config.store.write_default(scope, model),
            }
        };
        match (model, routes.as_ref()) {
            (Some(model), Some(routes)) => {
                self.config
                    .catalog
                    .commit_if_available_for(routes, model, Box::new(commit))
            }
            (Some(model), None) => self
                .config
                .catalog
                .commit_if_available(model, Box::new(commit)),
            (None, _) => commit(),
        }?;
        Ok(resolved)
    }
}
