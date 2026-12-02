//! 同一模型注册表供候选查询、选择验证和绑定后的调用使用。

use super::{ModelBackend, ModelFuture, ModelProviderService};
use cordis_rs::Service;
use core_contracts::{
    CallContext, ErrorCategory, KernelModelRequest, LegacyModelEventSink, ModelAdapter,
    ModelAdapterIdentity, ModelChunk, ModelChunkStream, ModelFailure, ModelProviderInfo, ModelRef,
    ModelReply, ModelSelectionCatalog, ModelSelectionCommit, ModelSelectionError,
    TextProviderIdentity,
};
use futures_util::{StreamExt, stream};
use std::{
    collections::{BTreeMap, btree_map::Entry},
    sync::{
        Arc, RwLock, Weak,
        atomic::{AtomicBool, Ordering},
    },
    time::Instant,
};

type ProviderRegistry = RwLock<RegistryState>;

pub type LegacyStreamProjector = for<'a> fn(
    ModelChunkStream<'a>,
    ModelRef,
    CallContext,
    Arc<dyn LegacyModelEventSink>,
) -> ModelChunkStream<'a>;

struct RegistryState {
    active: bool,
    providers: BTreeMap<String, Arc<Registration>>,
}

pub struct LlmRuntime {
    default: ModelRef,
    registry: Arc<ProviderRegistry>,
    legacy_projector: Option<LegacyStreamProjector>,
}

impl LlmRuntime {
    pub fn new(
        default: ModelRef,
        providers: Vec<ModelProviderInfo>,
        mut routes: BTreeMap<ModelRef, Arc<dyn ModelAdapter>>,
    ) -> Self {
        let providers = providers
            .into_iter()
            .map(|provider| {
                let adapters = provider
                    .models
                    .iter()
                    .filter_map(|model| {
                        let route = ModelRef {
                            provider_id: provider.id.clone(),
                            model_id: model.clone(),
                        };
                        routes
                            .remove(&route)
                            .map(|adapter| (model.clone(), adapter))
                    })
                    .collect();
                (
                    provider.id.clone(),
                    Arc::new(Registration::new(provider, adapters)),
                )
            })
            .collect();
        Self {
            default,
            registry: Arc::new(RwLock::new(RegistryState {
                active: true,
                providers,
            })),
            legacy_projector: None,
        }
    }

    /// 由模型运行时插件在装配期提供旧协议映射。
    pub fn with_legacy_stream_projector(mut self, projector: LegacyStreamProjector) -> Self {
        self.legacy_projector = Some(projector);
        self
    }

    pub fn default_model(&self) -> &ModelRef {
        &self.default
    }

    pub fn providers(&self) -> Vec<ModelProviderInfo> {
        let entries: Vec<_> = match self.registry.read() {
            Ok(registry) => registry.providers.values().cloned().collect(),
            Err(_) => return Vec::new(),
        };
        entries
            .iter()
            .filter_map(|entry| entry.available_models())
            .collect()
    }

    pub fn resolve(&self, model: &ModelRef) -> Option<ModelProviderService> {
        self.route(model).map(ModelProviderService::new)
    }

    /// Resolve a historical binding that predates explicit model references.
    /// An identity shared by multiple active models is ambiguous.
    pub fn resolve_unique_approval_identity(
        &self,
        identity: &TextProviderIdentity,
    ) -> Option<ModelProviderService> {
        let registrations: Vec<_> = self
            .registry
            .read()
            .ok()?
            .providers
            .values()
            .cloned()
            .collect();
        let mut matching = registrations
            .iter()
            .flat_map(|entry| {
                entry
                    .routes
                    .iter()
                    .map(|(model, route)| (&entry.provider.id, model, route))
            })
            .filter(|(_, _, route)| {
                route.identity.approval.as_ref() == Some(identity) && route.is_active()
            });
        let (provider_id, model_id, route) = matching.next()?;
        if matching.next().is_some() {
            return None;
        }
        let model = ModelRef {
            provider_id: provider_id.clone(),
            model_id: model_id.clone(),
        };
        Some(ModelProviderService::new(
            self.project_route(&model, route.clone()),
        ))
    }

    pub fn prepare_call(&self, model: &ModelRef) -> Result<PreparedCall, ErrorCategory> {
        self.route(model)
            .ok_or(ErrorCategory::Unavailable)?
            .prepare_call()
    }

    /// Cordis 卸载后，持有旧服务引用的调用方也无法注册或准备新调用。
    pub fn retire(&self) {
        let retired = {
            let mut registry = self
                .registry
                .write()
                .unwrap_or_else(|error| error.into_inner());
            registry.active = false;
            for registration in registry.providers.values() {
                registration.lease.store(false, Ordering::Release);
            }
            std::mem::take(&mut registry.providers)
        };
        drop(retired);
    }

    /// 注册开放路由，句柄退役时新调用不再取得该代次。
    pub fn register_adapter(
        &self,
        provider: ModelProviderInfo,
        adapters: BTreeMap<String, Arc<dyn ModelAdapter>>,
    ) -> Result<AdapterHandle, ErrorCategory> {
        let registration = Arc::new(Registration::validated(provider, adapters)?);
        let provider_id = registration.provider.id.clone();
        let lease = registration.lease.clone();
        let mut registry = self
            .registry
            .write()
            .map_err(|_| ErrorCategory::Unavailable)?;
        if !registry.active {
            return Err(ErrorCategory::Unavailable);
        }
        match registry.providers.entry(provider_id.clone()) {
            Entry::Vacant(entry) => {
                entry.insert(registration);
            }
            Entry::Occupied(_) => return Err(ErrorCategory::Conflict),
        }
        Ok(AdapterHandle {
            registry: Arc::downgrade(&self.registry),
            provider_id,
            lease,
        })
    }

    fn route(&self, model: &ModelRef) -> Option<AdapterRoute> {
        let route = self
            .registry
            .read()
            .ok()?
            .providers
            .get(&model.provider_id)?
            .routes
            .get(&model.model_id)?
            .clone();
        route.is_active().then(|| self.project_route(model, route))
    }

    fn project_route(&self, model: &ModelRef, mut route: AdapterRoute) -> AdapterRoute {
        route.legacy_projection = self
            .legacy_projector
            .map(|projector| (projector, model.clone()));
        route
    }
}

impl ModelSelectionCatalog for LlmRuntime {
    fn deployment_default(&self) -> &ModelRef {
        self.default_model()
    }

    fn is_available(&self, model: &ModelRef) -> bool {
        self.route(model).is_some()
    }

    fn commit_if_available(
        &self,
        model: &ModelRef,
        commit: ModelSelectionCommit<'_>,
    ) -> Result<(), ModelSelectionError> {
        // Evaluate adapter readiness outside the registry lock. Once the write is
        // admitted, registry mutations wait until it is durably committed.
        let route = self
            .route(model)
            .ok_or(ModelSelectionError::ModelUnavailable)?;
        let _registry = self
            .registry
            .read()
            .map_err(|_| ModelSelectionError::Unavailable)?;
        if !route.accepts_new_calls() {
            return Err(ModelSelectionError::ModelUnavailable);
        }
        commit()
    }
}

impl Service for LlmRuntime {
    const NAME: &'static str = "codeagent.model.catalog";
}

impl Drop for LlmRuntime {
    fn drop(&mut self) {
        self.retire();
    }
}

/// 单一接入代次的拥有者。配置变更可原子替换该代次。
pub struct AdapterHandle {
    registry: Weak<ProviderRegistry>,
    provider_id: String,
    lease: Arc<AtomicBool>,
}

impl AdapterHandle {
    /// Refresh model discovery without retiring calls already prepared for this provider.
    pub fn update_catalog(
        &self,
        provider: ModelProviderInfo,
        adapters: BTreeMap<String, Arc<dyn ModelAdapter>>,
    ) -> Result<(), ErrorCategory> {
        if provider.id != self.provider_id {
            return Err(ErrorCategory::Validation);
        }
        let mut registration = Registration::validated(provider, adapters)?;
        // The last reference to a proposed adapter can own another registration handle.
        let mut displaced = Vec::new();
        let registry = self.registry.upgrade().ok_or(ErrorCategory::Unavailable)?;
        let mut registry = registry.write().map_err(|_| ErrorCategory::Unavailable)?;
        let previous = registry
            .providers
            .get_mut(&self.provider_id)
            .ok_or(ErrorCategory::Unavailable)?;
        if !Arc::ptr_eq(&previous.lease, &self.lease) || !self.lease.load(Ordering::Acquire) {
            return Err(ErrorCategory::Conflict);
        }
        for (model, route) in &mut registration.routes {
            if let Some(existing) = previous.routes.get(model) {
                if existing.identity != route.identity {
                    return Err(ErrorCategory::Conflict);
                }
                displaced.push(std::mem::replace(route, existing.clone()));
            } else {
                route.lease = self.lease.clone();
            }
        }
        for (model, route) in &previous.routes {
            if !registration.routes.contains_key(model) {
                route.listed.store(false, Ordering::Release);
            }
        }
        registration.lease = self.lease.clone();
        let retired = std::mem::replace(previous, Arc::new(registration));
        drop(registry);
        drop(retired);
        Ok(())
    }

    pub fn replace(
        &mut self,
        provider: ModelProviderInfo,
        adapters: BTreeMap<String, Arc<dyn ModelAdapter>>,
    ) -> Result<(), ErrorCategory> {
        if provider.id != self.provider_id {
            return Err(ErrorCategory::Validation);
        }
        let registration = Arc::new(Registration::validated(provider, adapters)?);
        let registry = self.registry.upgrade().ok_or(ErrorCategory::Unavailable)?;
        let mut registry = registry.write().map_err(|_| ErrorCategory::Unavailable)?;
        let previous = registry
            .providers
            .get_mut(&self.provider_id)
            .ok_or(ErrorCategory::Unavailable)?;
        if !Arc::ptr_eq(&previous.lease, &self.lease) || !self.lease.load(Ordering::Acquire) {
            return Err(ErrorCategory::Conflict);
        }
        self.lease.store(false, Ordering::Release);
        self.lease = registration.lease.clone();
        let retired = std::mem::replace(previous, registration);
        drop(registry);
        drop(retired);
        Ok(())
    }
}

impl Drop for AdapterHandle {
    fn drop(&mut self) {
        let removed = self.registry.upgrade().and_then(|registry| {
            let mut registry = registry.write().unwrap_or_else(|error| error.into_inner());
            self.lease.store(false, Ordering::Release);
            if Arc::ptr_eq(
                &registry.providers.get(&self.provider_id)?.lease,
                &self.lease,
            ) {
                registry.providers.remove(&self.provider_id)
            } else {
                None
            }
        });
        drop(removed);
    }
}

struct Registration {
    provider: ModelProviderInfo,
    routes: BTreeMap<String, AdapterRoute>,
    lease: Arc<AtomicBool>,
}

impl Registration {
    fn validated(
        mut provider: ModelProviderInfo,
        adapters: BTreeMap<String, Arc<dyn ModelAdapter>>,
    ) -> Result<Self, ErrorCategory> {
        if provider.id.trim().is_empty()
            || provider.name.trim().is_empty()
            || !adapters.contains_key(&provider.default_model)
            || adapters.keys().any(|model| model.trim().is_empty())
        {
            return Err(ErrorCategory::Validation);
        }
        provider.models = adapters.keys().cloned().collect();
        let registration = Self::new(provider, adapters);
        if registration
            .routes
            .values()
            .any(|route| route.identity.approval.is_none())
        {
            return Err(ErrorCategory::Validation);
        }
        Ok(registration)
    }

    fn new(provider: ModelProviderInfo, adapters: BTreeMap<String, Arc<dyn ModelAdapter>>) -> Self {
        let lease = Arc::new(AtomicBool::new(true));
        let routes = adapters
            .into_iter()
            .map(|(model, adapter)| {
                let identity = adapter.identity();
                (
                    model,
                    AdapterRoute {
                        adapter,
                        identity,
                        lease: lease.clone(),
                        listed: Arc::new(AtomicBool::new(true)),
                        legacy_projection: None,
                    },
                )
            })
            .collect();
        Self {
            provider,
            routes,
            lease,
        }
    }

    fn available_models(&self) -> Option<ModelProviderInfo> {
        let mut provider = self.provider.clone();
        provider
            .models
            .retain(|model| self.routes.get(model).is_some_and(AdapterRoute::is_active));
        if !provider.models.contains(&provider.default_model) {
            provider.default_model = provider.models.first()?.clone();
        }
        Some(provider)
    }
}

#[derive(Clone)]
struct AdapterRoute {
    adapter: Arc<dyn ModelAdapter>,
    identity: ModelAdapterIdentity,
    lease: Arc<AtomicBool>,
    listed: Arc<AtomicBool>,
    legacy_projection: Option<(LegacyStreamProjector, ModelRef)>,
}

impl AdapterRoute {
    fn accepts_new_calls(&self) -> bool {
        self.lease.load(Ordering::Acquire) && self.listed.load(Ordering::Acquire)
    }

    fn require_active(&self) -> Result<(), ErrorCategory> {
        if self.is_active() {
            Ok(())
        } else {
            Err(ErrorCategory::Unavailable)
        }
    }

    fn prepare_call(&self) -> Result<PreparedCall, ErrorCategory> {
        self.require_active()?;
        Ok(PreparedCall {
            route: self.clone(),
            dispatched: false,
        })
    }

    fn check_start(&self, context: &CallContext) -> Result<(), ErrorCategory> {
        // A prepared call retains its adapter across model discovery updates.
        if !self.adapter.is_active() || !self.lease.load(Ordering::Acquire) {
            return Err(ErrorCategory::Unavailable);
        }
        if context.is_cancelled() {
            return Err(ErrorCategory::Cancelled);
        }
        if Instant::now() >= context.deadline {
            return Err(ErrorCategory::Timeout);
        }
        Ok(())
    }
}

/// 一次出站调用冻结模型适配器和路由代次。
pub struct PreparedCall {
    route: AdapterRoute,
    dispatched: bool,
}

enum ReplyMode {
    Measured,
    Unmeasured,
}

impl PreparedCall {
    pub fn stream<'a>(
        &'a mut self,
        request: KernelModelRequest<'a>,
        context: CallContext,
    ) -> Result<ModelChunkStream<'a>, ErrorCategory> {
        self.stream_with(request, context, ReplyMode::Measured)
    }

    fn stream_with<'a>(
        &'a mut self,
        request: KernelModelRequest<'a>,
        context: CallContext,
        mode: ReplyMode,
    ) -> Result<ModelChunkStream<'a>, ErrorCategory> {
        if std::mem::replace(&mut self.dispatched, true) {
            return Err(ErrorCategory::Conflict);
        }
        self.route.check_start(&context)?;
        let route = &self.route;
        let projection = route
            .legacy_projection
            .as_ref()
            .zip(context.model_call_metadata().legacy_event_sink.as_ref())
            .map(|((project, model), sink)| {
                (*project, model.clone(), context.clone(), sink.clone())
            });
        let start = stream::once(async move {
            // 流是惰性的。直到首次轮询才允许打开出站调用。
            if let Err(error) = route.check_start(&context) {
                return Box::pin(stream::iter([ModelChunk::Finish(Err(error.into()))]))
                    as ModelChunkStream<'a>;
            }
            let source = match mode {
                ReplyMode::Measured => route.adapter.stream(request, context),
                ReplyMode::Unmeasured => route.adapter.stream_unmeasured(request, context),
            };
            match projection {
                Some((project, model, context, sink)) => project(source, model, context, sink),
                None => source,
            }
        });
        Ok(Box::pin(start.flatten()))
    }

    pub async fn complete(
        &mut self,
        request: KernelModelRequest<'_>,
        context: CallContext,
    ) -> Result<ModelReply, ModelFailure> {
        self.complete_with(request, context, ReplyMode::Measured)
            .await
    }

    async fn complete_with(
        &mut self,
        request: KernelModelRequest<'_>,
        context: CallContext,
        mode: ReplyMode,
    ) -> Result<ModelReply, ModelFailure> {
        let mut stream = self.stream_with(request, context.clone(), mode)?;
        while let Some(chunk) = stream.next().await {
            match chunk {
                ModelChunk::TextDelta { text, .. } => context.emit_token(&text),
                ModelChunk::BlockStart(_) | ModelChunk::BlockCompleted { .. } => {}
                ModelChunk::Finish(result) => return result,
            }
        }
        Err(ErrorCategory::Validation.into())
    }
}

impl ModelBackend for AdapterRoute {
    fn is_active(&self) -> bool {
        self.adapter.is_active() && self.accepts_new_calls()
    }

    fn preflight(
        &self,
        request: &KernelModelRequest<'_>,
        context: &CallContext,
    ) -> Result<(), ErrorCategory> {
        self.require_active()?;
        self.adapter.preflight(request, context)
    }

    fn text_provider_identity(&self) -> Option<TextProviderIdentity> {
        self.identity.text.clone()
    }

    fn approval_provider_identity(&self) -> Option<TextProviderIdentity> {
        self.identity.approval.clone()
    }

    fn pins_dispatch_configuration(&self) -> bool {
        self.identity.pins_dispatch_configuration
    }

    fn complete<'a>(
        &'a self,
        request: KernelModelRequest<'a>,
        context: CallContext,
    ) -> ModelFuture<'a, ErrorCategory> {
        Box::pin(async move {
            self.prepare_call()?
                .complete_with(request, context, ReplyMode::Unmeasured)
                .await
                .map_err(|failure| failure.category)
        })
    }

    fn complete_measured<'a>(
        &'a self,
        request: KernelModelRequest<'a>,
        context: CallContext,
    ) -> ModelFuture<'a, ModelFailure> {
        Box::pin(async move { self.prepare_call()?.complete(request, context).await })
    }
}
