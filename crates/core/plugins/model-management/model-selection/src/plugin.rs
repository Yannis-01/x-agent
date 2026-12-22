use agent_runtime_activity::{DetachedWritePermit, DetachedWrites};
use agent_runtime_contracts::TurnAdmissionScope;
use cordis_plugin_sdk::{GenerationCancellation, InjectSpec, Plugin, PluginRunContext, Service};
use core_contracts::{ModelRef, ModelRole, ModelRouteScope, SessionId};
use core_runtime_services::http_server::HttpServerService;
use model_access_contracts::{
    ModelSelectionBackend, ModelSelectionCatalog, ModelSelectionError, ModelSelectionStore,
    SessionModelChoice,
};
use model_selection_contracts::services::ModelSelector;
use model_selection_contracts::{
    SessionModelRequest, SessionModelUpdate, TranscriptModelError, TranscriptModelReader,
    TranscriptModelSelect, TranscriptModelSelection, TranscriptModelSelector, TranscriptModelWrite,
    TranscriptModelWriter,
};
use std::{convert::Infallible, future::Future, io, pin::Pin, sync::Arc};

use crate::TranscriptModelStore;
use crate::http::{
    CatalogReader, CatalogScopeResolver, DefaultModelUpdater, HttpState, ProvidersReadCheck,
    RefreshPublisher,
};

mod factory;
mod preferences;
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

type ModelResolver = dyn Fn(Option<&ModelRouteScope>, ModelRef) -> Option<ModelRef> + Send + Sync;
type SettingsSync = dyn Fn(
        Option<ModelRouteScope>,
        ModelRef,
        bool,
    ) -> Pin<Box<dyn Future<Output = (bool, bool)> + Send>>
    + Send
    + Sync;
type SettingsDefault =
    dyn Fn(Option<&ModelRouteScope>) -> Result<Option<ModelRef>, ModelSelectionError> + Send + Sync;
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
    settings_default: Option<Arc<SettingsDefault>>,
    settings_sync: Option<Arc<SettingsSync>>,
    named_defaults: Option<Arc<NamedDefaults>>,
    model_resolver: Option<Arc<ModelResolver>>,
    transcript_scope: Option<crate::TranscriptScopeResolver>,
    catalog_reader: Option<CatalogReader>,
    scope_resolver: Option<CatalogScopeResolver>,
    refresh_publisher: Option<RefreshPublisher>,
    catalog_refresh: Option<crate::CatalogRefresh>,
    catalog_changed: Option<RefreshPublisher>,
    providers_read: Option<ProvidersReadCheck>,
    default_model_updater: Option<DefaultModelUpdater>,
}

impl SelectionConfig {
    /// The host supplies access to the authorized user and workspace layers.
    pub fn with_settings_sync<F, Fut>(mut self, sync: F) -> Self
    where
        F: Fn(Option<ModelRouteScope>, ModelRef, bool) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = (bool, bool)> + Send + 'static,
    {
        self.settings_sync = Some(Arc::new(move |scope, model, user| {
            Box::pin(sync(scope, model, user))
        }));
        self
    }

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
            settings_default: None,
            settings_sync: None,
            named_defaults: None,
            model_resolver: None,
            transcript_scope: None,
            catalog_reader: None,
            scope_resolver: None,
            refresh_publisher: None,
            catalog_refresh: None,
            catalog_changed: None,
            providers_read: None,
            default_model_updater: None,
        }
    }

    /// 使用宿主已发布的模型目录补齐省略的接入标识。
    pub fn with_model_resolver(mut self, resolver: Arc<ModelResolver>) -> Self {
        self.model_resolver = Some(resolver);
        self
    }

    /// 接入会话元数据服务。
    pub fn with_transcript_models(mut self, store: TranscriptModelStore) -> Self {
        self.transcript_models = Some(store);
        self
    }

    pub fn with_settings_default(
        mut self,
        read: impl Fn(Option<&ModelRouteScope>) -> Result<Option<ModelRef>, ModelSelectionError>
        + Send
        + Sync
        + 'static,
    ) -> Self {
        self.settings_default = Some(Arc::new(read));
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

    /// The host may serve external catalogs without the custom-model plugin.
    pub fn with_catalog_changed(mut self, changed: RefreshPublisher) -> Self {
        self.catalog_changed = Some(changed);
        self
    }

    pub fn with_catalog_refresh(mut self, refresh: crate::CatalogRefresh) -> Self {
        self.catalog_refresh = Some(refresh);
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
        let mut config = config.clone();
        if let Some(store) = &mut config.transcript_models {
            store.enable_notifications(context.clone());
        }
        let selection = Selection {
            config: config.clone(),
            generation: context.cancellation(),
            writes,
            preferences: Default::default(),
            runtime: tokio::runtime::Handle::current(),
        };
        let selector = Arc::new(selection.selector());
        context
            .provide(selector.clone())
            .map_err(io::Error::other)?;
        if let Some(store) = &config.transcript_models {
            context
                .provide(Arc::new(store.clone()))
                .map_err(io::Error::other)?;
            let transcript = Arc::new(selection);
            session_hooks::mount(&context, &transcript, store).map_err(io::Error::other)?;
            context
                .provide(Arc::new(TranscriptModelSelection(Arc::new(store.clone()))))
                .map_err(io::Error::other)?;
            let selector = Arc::new(TranscriptModelSelector(transcript.clone()));
            context
                .provide(Arc::new(TranscriptModelWriter(transcript)))
                .map_err(io::Error::other)?;
            context.provide(selector).map_err(io::Error::other)?;
        }
        if let Ok(server) = context.service_snapshot::<HttpServerService>() {
            let registrar = server.registrar_for(&context).map_err(io::Error::other)?;
            let (mut refresh, rx) = crate::refresh::Coordinator::new(
                config.catalog_refresh.clone(),
                config.refresh_publisher.clone(),
                config.catalog_changed.clone(),
            );
            refresh.context = Some(context.context().clone().root());
            refresh.listen(&context)?;
            context
                .provide(Arc::new(refresh.deployment_refresh_activity()))
                .map_err(io::Error::other)?;
            if let Some(reader) = config.catalog_reader.clone() {
                let stop = context.cancellation();
                let worker = refresh.clone();
                let task = tokio::spawn(async move {
                    tokio::select! {
                        biased;
                        _ = stop.cancelled() => {},
                        _ = worker.run(rx, reader) => {},
                    }
                });
                context
                    .defer("stop model catalog refresh", move || async move {
                        task.abort();
                        let _ = task.await;
                        Ok::<_, Infallible>(())
                    })
                    .map_err(io::Error::other)?;
            }
            crate::http::register(
                &context,
                &registrar,
                Arc::new(HttpState {
                    selector: selector.clone(),
                    catalog: config.catalog.clone(),
                    context: context.context().clone().root(),
                    catalog_reader: config.catalog_reader.clone(),
                    scope_resolver: config.scope_resolver.clone(),
                    refresh,
                    providers_read: config.providers_read.clone(),
                    default_model_updater: config.default_model_updater.clone(),
                }),
            )
            .map_err(io::Error::other)?;
        }
        Ok(())
    }
}

impl Selection {
    fn selector(&self) -> ModelSelector {
        let selection = self.clone();
        let mut selector =
            ModelSelector::new(self.clone()).with_default_update(Box::new(move |scope, model| {
                selection.update_default(scope, model)
            }));
        if let Some(fallback) = &self.config.catalog_fallback {
            let fallback = fallback.clone();
            selector = selector.with_catalog_fallback(Box::new(move |routes| fallback(routes)));
        }
        selector
    }

    fn transcript(&self) -> Result<&TranscriptModelStore, TranscriptModelError> {
        self.config
            .transcript_models
            .as_ref()
            .ok_or(TranscriptModelError::Unavailable)
    }

    fn model_name(&self, model: &ModelRef) -> Result<Option<String>, TranscriptModelError> {
        self.config
            .named_defaults
            .as_ref()
            .map_or(Ok(None), |names| {
                (names.name)(model).map_err(|_| TranscriptModelError::Unavailable)
            })
    }

    // Keep the authenticated workspace on inference calls. For unscoped requests,
    // let the host resolve project settings from the registered session.
    async fn resolve_session_routes(
        &self,
        id: &SessionId,
        routes: Option<ModelRouteScope>,
    ) -> Result<Option<ModelRouteScope>, ModelSelectionError> {
        let selection = self.clone();
        let id = id.clone();
        tokio::task::spawn_blocking(move || {
            selection.require_active()?;
            selection.session_routes(&id, routes)
        })
        .await
        .map_err(|_| ModelSelectionError::Unavailable)?
    }

    fn session_routes(
        &self,
        id: &SessionId,
        routes: Option<ModelRouteScope>,
    ) -> Result<Option<ModelRouteScope>, ModelSelectionError> {
        if let Some(resolve) = &self.config.transcript_scope
            && routes
                .as_ref()
                .is_none_or(|scope| scope.workspace_id.is_none())
        {
            return resolve(id, routes.as_ref().map(|scope| scope.owner_id.as_str()));
        }
        Ok(routes)
    }

    async fn resolve_initial_model(
        &self,
        routes: Option<ModelRouteScope>,
        use_catalog_fallback: bool,
    ) -> Result<ModelRef, ModelSelectionError> {
        let selector = self.selector();
        let selection = self.clone();
        let catalog = self.config.catalog.clone();
        tokio::task::spawn_blocking(move || {
            let scope = routes
                .as_ref()
                .map_or(TurnAdmissionScope::Launcher, |routes| {
                    TurnAdmissionScope::Owner(&routes.owner_id)
                });
            // 新会话按可用性依次选择工作区配置、个人默认、部署配置。自定义
            // Provider 的声明只提供候选。创建与读取还可回退到目录文本模型，
            // 无候选返回 ModelUnavailable。显式恢复失败时不改写已有选择。
            if !use_catalog_fallback
                && let Some(scope) = routes.as_ref()
                && let Some(model) = selection.project_selection(scope)?
            {
                return Ok(model);
            }
            if !use_catalog_fallback && let Some(saved) = selector.default_preference(scope)? {
                let available = routes.as_ref().map_or_else(
                    || catalog.is_available(&saved),
                    |scope| catalog.is_available_for(scope, &saved),
                );
                return available
                    .then_some(saved)
                    .ok_or(ModelSelectionError::ModelUnavailable);
            }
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

impl TranscriptModelSelect for Selection {
    fn update_session<'a>(
        &'a self,
        id: &'a SessionId,
        caller: Option<ModelRouteScope>,
        target: Option<ModelRef>,
    ) -> model_selection_contracts::SessionModelUpdateFuture<'a> {
        let request = target.map_or(
            SessionModelRequest::RestoreDefault,
            SessionModelRequest::Set,
        );
        Box::pin(self.apply_selection(id, caller, request, SelectionSource::User))
    }

    fn session_project<'a>(
        &'a self,
        id: &'a SessionId,
        routes: Option<ModelRouteScope>,
    ) -> model_selection_contracts::SessionRouteFuture<'a> {
        Box::pin(self.resolve_session_routes(id, routes))
    }

    fn select<'a>(
        &'a self,
        session_id: &'a SessionId,
        routes: Option<ModelRouteScope>,
        request: SessionModelRequest,
    ) -> Pin<Box<dyn Future<Output = Result<ModelRef, ModelSelectionError>> + Send + 'a>> {
        Box::pin(async move {
            self.apply_selection(session_id, routes, request, SelectionSource::Internal)
                .await
                .map(|update| update.model)
        })
    }
}

enum SelectionSource {
    Internal,
    User,
}

impl Selection {
    async fn apply_selection(
        &self,
        session_id: &SessionId,
        caller: Option<ModelRouteScope>,
        request: SessionModelRequest,
        source: SelectionSource,
    ) -> Result<SessionModelUpdate, ModelSelectionError> {
        if self.generation.is_cancelled() {
            return Err(ModelSelectionError::Unavailable);
        }
        let session = self
            .transcript()
            .map_err(transcript_error)?
            .session(session_id)
            .await
            .map_err(transcript_error)?;
        if matches!(request, SessionModelRequest::Read)
            && let Some(model) = session.get().await.map_err(transcript_error)?
        {
            return Ok(SessionModelUpdate { model, sync: None });
        }
        let promote = matches!(source, SelectionSource::User)
            && matches!(request, SessionModelRequest::Set(_))
            && caller
                .as_ref()
                .is_none_or(|scope| scope.owner_id == "local-user")
            && !session.memory_only().map_err(transcript_error)?;
        let routes = self.resolve_session_routes(session_id, caller).await?;
        let model = match request {
            SessionModelRequest::Read => {
                let model = self.resolve_initial_model(routes, true).await?;
                let name = self.model_name(&model).map_err(transcript_error)?;
                let _permit = self.admit_write()?;
                return session
                    .fill(model, name, false)
                    .await
                    .map(|model| SessionModelUpdate { model, sync: None })
                    .map_err(transcript_error);
            }
            SessionModelRequest::Set(model) => self
                .config
                .model_resolver
                .as_ref()
                .and_then(|resolve| resolve(routes.as_ref(), model))
                .ok_or(ModelSelectionError::ModelUnavailable)?,
            SessionModelRequest::RestoreDefault => {
                let model = self.resolve_initial_model(routes.clone(), false).await?;
                self.resolve_reference(routes.as_ref(), &model)?
            }
        };
        let name = self.model_name(&model).map_err(transcript_error)?;
        let _permit = self.admit_write()?;
        session.set(&model, name).await.map_err(transcript_error)?;
        let sync = if promote {
            Some(self.remember_selection(session_id, routes, &model).await)
        } else {
            None
        };
        Ok(SessionModelUpdate { model, sync })
    }
}

fn transcript_error(error: TranscriptModelError) -> ModelSelectionError {
    match error {
        TranscriptModelError::SessionNotFound => ModelSelectionError::SessionNotFound,
        TranscriptModelError::Unavailable => ModelSelectionError::Unavailable,
    }
}

tokio::task_local! {
    static CREATION_PROJECT: ModelRouteScope;
}

/// Carry only the trusted model scope through the creation request.
pub async fn with_launcher_project<F: Future>(scope: ModelRouteScope, request: F) -> F::Output {
    CREATION_PROJECT.scope(scope, request).await
}

fn creation_routes(routes: Option<ModelRouteScope>) -> Option<ModelRouteScope> {
    let project = CREATION_PROJECT.try_with(Clone::clone).ok();
    match (routes, project) {
        // A user-only result must also override a supplied ID after trust is
        // revoked. Otherwise a previously cached project can still be selected.
        (Some(route), Some(project))
            if route.owner_id == project.owner_id
                && (route.workspace_id.is_none() || project.workspace_id.is_none()) =>
        {
            Some(project)
        }
        (route, project) => route.or(project),
    }
}

impl TranscriptModelWrite for Selection {
    fn initial_model(
        &self,
        routes: Option<ModelRouteScope>,
    ) -> Pin<Box<dyn Future<Output = Result<ModelRef, ModelSelectionError>> + Send + '_>> {
        let routes = creation_routes(routes);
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
        let project = creation_routes(routes.cloned());
        let available = match project.as_ref() {
            Some(routes) => self.config.catalog.is_available_for(routes, model),
            None => self.config.catalog.is_available(model),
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
            let _permit = self
                .admit_write()
                .map_err(|_| TranscriptModelError::Unavailable)?;
            self.transcript()?
                .session(session_id)
                .await?
                .set(model, name)
                .await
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
            let _permit = self
                .admit_write()
                .map_err(|_| TranscriptModelError::Unavailable)?;
            self.transcript()?
                .session(session_id)
                .await?
                .fill(model.clone(), name, true)
                .await
                .map(drop)
        })
    }
}

#[derive(Clone)]
struct Selection {
    config: SelectionConfig,
    generation: GenerationCancellation,
    writes: DetachedWrites,
    preferences: Arc<tokio::sync::Mutex<()>>,
    runtime: tokio::runtime::Handle,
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

    // 现有同步契约只接纳本机可信调用。设备通过宿主鉴权后的异步入口携带路由范围。
    fn session_request(
        &self,
        session_id: &str,
        scope: TurnAdmissionScope<'_>,
        request: SessionModelRequest,
    ) -> Result<ModelRef, ModelSelectionError> {
        self.require_active()?;
        if !matches!(scope, TurnAdmissionScope::Launcher) {
            return Err(ModelSelectionError::SessionNotFound);
        }
        let id = SessionId::from(session_id);
        let run = || match &request {
            // current 可能在 Cordis 的 Turn 回调里。只等待读取和默认值解析，
            // 同步等待 fill 会让写前事件等不到当前回调让出执行权。
            SessionModelRequest::Read => self.runtime.block_on(self.read_for_sync_caller(&id)),
            _ => self
                .runtime
                .block_on(self.select(&id, None, request.clone())),
        };
        match tokio::runtime::Handle::try_current() {
            Err(_) => run(),
            Ok(handle) if handle.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread => {
                tokio::task::block_in_place(run)
            }
            Ok(_) if matches!(request, SessionModelRequest::Read) => {
                self.read_on_single_thread(&id)
            }
            // 单线程不能同步等待由同一运行时派发的写入事件。HTTP 切模直接调用异步 select。
            Ok(_) => Err(ModelSelectionError::Unavailable),
        }
    }

    async fn read_for_sync_caller(&self, id: &SessionId) -> Result<ModelRef, ModelSelectionError> {
        let store = self.transcript().map_err(transcript_error)?;
        if let Some(model) = store.get(id).await.map_err(transcript_error)? {
            return Ok(model);
        }
        let routes = self.resolve_session_routes(id, None).await?;
        let model = self.resolve_initial_model(routes, true).await?;
        self.defer_initial_model(id, model)
    }

    fn read_on_single_thread(&self, id: &SessionId) -> Result<ModelRef, ModelSelectionError> {
        use std::task::{Context, Poll, Waker};
        let store = self.transcript().map_err(transcript_error)?;
        let mut read = store.get(id);
        // 已打开的会话通常在第一次轮询时就返回。冷读只等待读取，不等待写入事件。
        let saved = match read.as_mut().poll(&mut Context::from_waker(Waker::noop())) {
            Poll::Ready(result) => result,
            Poll::Pending => std::thread::scope(|scope| {
                scope
                    .spawn(|| self.runtime.block_on(read))
                    .join()
                    .map_err(|_| ModelSelectionError::Unavailable)
            })?,
        }
        .map_err(transcript_error)?;
        if let Some(model) = saved {
            return Ok(model);
        }
        let routes = self.session_routes(id, None)?;
        let scope = routes
            .as_ref()
            .map_or(TurnAdmissionScope::Launcher, |scope| {
                TurnAdmissionScope::Owner(&scope.owner_id)
            });
        let model = self
            .selector()
            .initial_model_with_fallback(scope, routes.as_ref())?;
        self.defer_initial_model(id, model)
    }

    // fill 会在写锁内复查，避免迟到的默认值覆盖用户已提交的选择。
    fn defer_initial_model(
        &self,
        id: &SessionId,
        model: ModelRef,
    ) -> Result<ModelRef, ModelSelectionError> {
        let permit = self.admit_write()?;
        let selection = self.clone();
        let id = id.clone();
        let initial = model.clone();
        self.runtime.spawn(async move {
            let _permit = permit;
            let result = async {
                let name = selection.model_name(&initial)?;
                selection
                    .transcript()?
                    .session(&id)
                    .await?
                    .fill(initial, name, false)
                    .await
            }
            .await;
            if result.is_err() {
                agent_telemetry::event!(Warn, "failed to initialize session model");
                tracing::warn!("failed to initialize session model");
            }
        });
        Ok(model)
    }
}

impl ModelSelectionBackend for Selection {
    fn current(
        &self,
        session_id: &str,
        scope: TurnAdmissionScope<'_>,
    ) -> Result<SessionModelChoice, ModelSelectionError> {
        let model = self.session_request(session_id, scope, SessionModelRequest::Read)?;
        Ok(SessionModelChoice {
            stored: Some(model.clone()),
            model,
            revision: None,
        })
    }

    fn select_for_session(
        &self,
        session_id: &str,
        scope: TurnAdmissionScope<'_>,
        model: &ModelRef,
    ) -> Result<(), ModelSelectionError> {
        self.session_request(session_id, scope, SessionModelRequest::Set(model.clone()))
            .map(drop)
    }

    fn restore_default(
        &self,
        session_id: &str,
        scope: TurnAdmissionScope<'_>,
    ) -> Result<ModelRef, ModelSelectionError> {
        self.session_request(session_id, scope, SessionModelRequest::RestoreDefault)
    }

    fn resolve_role(
        &self,
        role: ModelRole,
        session_id: Option<&str>,
        scope: Option<TurnAdmissionScope<'_>>,
    ) -> Result<ModelRef, ModelSelectionError> {
        self.require_active()?;
        let scope = scope.unwrap_or(TurnAdmissionScope::Launcher);
        let stored = session_id.map(|id| self.current(id, scope)).transpose()?;
        let routes = match scope {
            TurnAdmissionScope::Owner(owner) => Some(ModelRouteScope::new(owner, None)),
            TurnAdmissionScope::Launcher => None,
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
        if let Some(read) = &self.config.settings_default
            && let Some(model) = read(None)?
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
        if let Some(model) = self.project_selection(routes)? {
            return Ok(model);
        }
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
    fn project_selection(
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
        Ok(None)
    }

    fn configured_default(
        &self,
        routes: &ModelRouteScope,
    ) -> Result<Option<ModelRef>, ModelSelectionError> {
        if let Some(read) = &self.config.settings_default
            && let Some(model) = read(Some(routes))?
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
