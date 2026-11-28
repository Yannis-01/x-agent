//! 代次资源的登记、原子可见和撤回。

mod effects;
mod listeners;
mod observers;
mod owned;
mod services;
pub use effects::{EffectGroupFailure, ResourceGroup};
mod tasks;
pub use owned::MountError;
pub(crate) use owned::OwnershipTree;
pub use owned::{AdoptPluginError, DetachPluginError, DetachedPlugin, OwnedPlugin};
pub use services::ServicePublication;
pub use tasks::{TaskError, TaskHandle};

use crate::{
    Context, EffectHandle, EventScope, FiberId, GenerationCancellation, GenerationClosed, Service,
    ServicePublishError, ServiceRealm, ServiceRealmError,
    effect::{Cleanup, CleanupError, Generation, RegistrationError},
    event::{DispatchError, ListenerOccurrence, RetiredListener, StagedListener},
    lifecycle::{UpdateControl, UpdateControls, UpdatePreview, in_fiber},
    observation::ObservationKind,
    runtime::RuntimeInner,
    service::{BoundDependency, DependencyTarget, Publication},
};
use std::{
    any::Any,
    future::Future,
    ops::Deref,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum ResourceError {
    #[error(transparent)]
    Closed(#[from] GenerationClosed),
    #[error(transparent)]
    Service(#[from] ServicePublishError),
    #[error(transparent)]
    ServiceUpdate(#[from] crate::ServiceUpdateError),
    #[error(transparent)]
    Event(#[from] DispatchError),
    #[error(transparent)]
    ListenerPolicy(#[from] crate::ListenerRegistrationError),
}

impl From<RegistrationError<ResourceError>> for ResourceError {
    fn from(error: RegistrationError<ResourceError>) -> Self {
        match error {
            RegistrationError::Closed(error) => Self::Closed(error),
            RegistrationError::Publish(error) => error,
        }
    }
}

pub(crate) type ApplyCommitError = ResourceError;

#[derive(Clone)]
pub struct PluginRunContext {
    context: Context,
    id: FiberId,
    pub(crate) generation: Arc<Generation>,
    pub(crate) resources: Arc<Mutex<Resources>>,
    controls: Arc<UpdateControls>,
}

#[derive(Default)]
pub(crate) struct Resources {
    published: bool,
    services: Vec<Publication>,
    listeners: Vec<ListenerResource>,
    children: std::collections::BTreeMap<FiberId, crate::FiberHandle>,
}

/// A context's definition-side service view; resources and generation stay weak.
pub(crate) struct RunAccess {
    runtime: std::sync::Weak<RuntimeInner>,
    generation: std::sync::Weak<Generation>,
    resources: std::sync::Weak<Mutex<Resources>>,
    bindings: Arc<crate::service::ServiceBindings>,
    private_events: AtomicBool,
}
impl RunAccess {
    pub(crate) fn staged_listeners(&self) -> Vec<StagedListener> {
        if !self.private_events.load(Ordering::Acquire)
            || self
                .generation
                .upgrade()
                .is_none_or(|generation| generation.is_cancelled())
        {
            return Vec::new();
        }
        self.resources
            .upgrade()
            .map(|resources| {
                resources
                    .lock()
                    .expect("generation resources")
                    .listeners
                    .iter()
                    .filter_map(|entry| entry.staged.clone())
                    .collect()
            })
            .unwrap_or_default()
    }
    pub(crate) fn generation(&self) -> std::sync::Weak<Generation> {
        self.generation.clone()
    }
    pub(crate) fn lookup<S: Service>(
        &self,
        key: crate::service::ServiceKey,
    ) -> Result<Arc<S>, crate::ServiceLookupError> {
        self.publication::<S>(key)?.value::<S>()
    }
    pub(crate) fn publication<S: Service>(
        &self,
        key: crate::service::ServiceKey,
    ) -> Result<Publication, crate::ServiceLookupError> {
        if self
            .generation
            .upgrade()
            .is_none_or(|generation| generation.is_closed())
        {
            return Err(crate::ServiceLookupError::InactiveContext);
        }
        let own = self.resources.upgrade().and_then(|resources| {
            resources
                .lock()
                .expect("generation resources")
                .services
                .iter()
                .rev()
                .find(|entry| entry.key == key)
                .cloned()
        });
        if let Some(own) = own {
            return Ok(own);
        }
        if self.bindings.declares(key) {
            return self.bindings.publication::<S>(key);
        }
        if std::any::TypeId::of::<S>() == std::any::TypeId::of::<crate::LoggerService>()
            && let Some(runtime) = self.runtime.upgrade()
        {
            return runtime.catalog().services.publication::<S>(key, true);
        }
        Err(crate::ServiceLookupError::Undeclared { name: S::NAME })
    }
}

struct ListenerResource {
    staged: Option<StagedListener>,
    registration: Arc<ListenerRegistration>,
}

struct ListenerRegistration {
    name: &'static str,
    occurrence: ListenerOccurrence,
    retired: Mutex<Option<RetiredListener>>,
}

impl Deref for PluginRunContext {
    type Target = Context;
    fn deref(&self) -> &Context {
        &self.context
    }
}

impl PluginRunContext {
    /// Synchronous configuration middleware, including other Fibers in the
    /// selected namespace. Registration uses ordinary listener ownership.
    pub fn on_config<F>(
        &self,
        options: crate::ListenerOptions,
        callback: F,
    ) -> Result<EffectHandle, ResourceError>
    where
        F: Fn(
                crate::ConfigRequest,
                crate::ConfigNext,
            ) -> Result<crate::ConfigValue, crate::ConfigError>
            + Send
            + Sync
            + 'static,
    {
        self.listen::<crate::InternalConfig>(
            options,
            crate::Listener::sync(move |_, request: crate::ConfigRequest| {
                let next = request.next().map_err(crate::CallbackError::with_source)?;
                callback(request, next).map_err(crate::CallbackError::with_source)
            }),
        )
    }
    pub(crate) fn new(
        mut context: Context,
        id: FiberId,
        generation: Arc<Generation>,
        controls: Arc<UpdateControls>,
        bindings: Arc<crate::service::ServiceBindings>,
    ) -> Self {
        let resources = Arc::new(Mutex::new(Resources::default()));
        context.access = Some(Arc::new(RunAccess {
            runtime: Arc::downgrade(&context.inner),
            generation: Arc::downgrade(&generation),
            resources: Arc::downgrade(&resources),
            bindings: bindings.clone(),
            private_events: AtomicBool::new(true),
        }));
        context.refresh_view();
        let retiring = resources.clone();
        let closing = Arc::downgrade(&generation);
        let cancellation = generation.cancellation();
        generation.set_close_barrier(async move {
            let graceful = || closing.upgrade().is_some_and(|generation| generation.is_graceful());
            if graceful() {
                let services = retiring.lock().expect("generation resources").services.clone();
                for service in services { service.readers.drain_leases(Some(id)).await; }
                let listeners: Vec<_> = retiring.lock().expect("generation resources").listeners.iter().map(|listener| listener.registration.occurrence.clone()).collect();
                for listener in listeners { in_fiber(id, listener.drain_gracefully()).await; }
            }
            let children: Vec<_> = retiring
                .lock()
                .expect("generation resources")
                .children
                .values()
                .cloned()
                .collect();
            for child in &children {
                if graceful() { child.request_retire(); } else { child.request_stop(); }
            }
            for child in children {
                let _wait = crate::wait_graph::WaitEdge::mandatory(
                    Some(crate::wait_graph::WaitNode::Fiber(id)),
                    crate::wait_graph::WaitNode::Fiber(child.id()),
                );
                if graceful() {
                    let retire = in_fiber(id, child.retire());
                    tokio::pin!(retire);
                    tokio::select! { biased;
                        _ = cancellation.cancelled() => { child.request_dispose(); let _ = retire.await; },
                        _ = &mut retire => {},
                    }
                } else { let _ = in_fiber(id, child.dispose()).await; }
            }
            let services = retiring
                .lock()
                .expect("generation resources")
                .services
                .clone();
            for service in services {
                service.readers.drain(Some(id)).await;
            }
        });
        let retained = resources.clone();
        generation
            .register("generation resources", move || async move {
                drop(retained);
                Ok::<_, std::convert::Infallible>(())
            })
            .expect("new generation is open")
            .hidden();
        {
            let release = bindings.clone();
            generation
                .register("dependency bindings", move || async move {
                    release.release();
                    Ok::<_, std::convert::Infallible>(())
                })
                .expect("new generation is open")
                .hidden();
        }
        Self {
            context,
            id,
            generation,
            resources,
            controls,
        }
    }

    pub fn with_child_event_scope(&self) -> Self {
        self.with_context(self.context.with_child_event_scope())
    }

    pub fn with_event_scope(&self, scope: EventScope) -> Result<Self, DispatchError> {
        Ok(self.with_context(self.context.with_event_scope(scope)?))
    }

    pub fn with_realm<S: Service>(&self, realm: ServiceRealm) -> Result<Self, ServiceRealmError> {
        Ok(self.with_context(self.context.with_realm::<S>(realm)?))
    }

    pub fn with_event_namespace(
        &self,
        namespace: crate::EventNamespace,
    ) -> Result<Self, DispatchError> {
        Ok(self.with_context(self.context.with_event_namespace(namespace)?))
    }

    pub fn with_intercept<S: Service>(&self, config: impl Any + Send + Sync) -> Self {
        self.with_context(self.context.with_intercept::<S>(config))
    }

    pub fn with_extension<T: Any + Send + Sync>(&self, value: T) -> Self {
        self.with_context(self.context.with_extension(value))
    }

    pub fn with_base_url(&self, value: impl Into<Arc<str>>) -> Self {
        self.with_context(self.context.with_base_url(value))
    }

    pub(crate) fn with_context(&self, context: Context) -> Self {
        // 派生视图沿用所属 Fiber 和同一代次的登记、发布、清理责任。
        Self {
            context,
            ..self.clone()
        }
    }

    pub fn cancellation(&self) -> GenerationCancellation {
        self.generation.cancellation()
    }

    /// Resolve a declared dependency from this generation's committed view.
    /// Own staged provisions are readable before publication, as in TS Cordis.
    pub fn service<S: Service>(&self) -> Result<Arc<S>, crate::ServiceLookupError> {
        self.context.bound_service::<S>()
    }

    pub fn service_ref<S: Service>(
        &self,
    ) -> Result<crate::ServiceRef<S>, crate::ServiceLookupError> {
        crate::ServiceRef::new(
            self.context.service_publication::<S>()?,
            self.context.clone(),
            Some(Arc::downgrade(&self.generation)),
        )
    }

    pub fn is_cancelled(&self) -> bool {
        self.generation.cancellation().is_cancelled()
    }
    pub fn is_closing(&self) -> bool {
        self.generation.is_cancelled()
    }

    pub async fn cancelled(&self) {
        self.generation.cancelled().await;
    }

    pub fn defer<F, Fut, E>(
        &self,
        label: impl Into<Arc<str>>,
        cleanup: F,
    ) -> Result<EffectHandle, GenerationClosed>
    where
        F: FnOnce() -> Fut + Send + 'static,
        Fut: Future<Output = Result<(), E>> + Send + 'static,
        E: Into<CleanupError> + 'static,
    {
        let id = self.id;
        self.generation
            .register(label, move || in_fiber(id, async { cleanup().await }))
    }

    pub fn defer_sync<F, E>(
        &self,
        label: impl Into<Arc<str>>,
        cleanup: F,
    ) -> Result<EffectHandle, GenerationClosed>
    where
        F: FnOnce() -> Result<(), E> + Send + 'static,
        E: Into<CleanupError> + 'static,
    {
        self.defer(label, move || async move { cleanup().map_err(Into::into) })
    }

    pub fn context(&self) -> &Context {
        &self.context
    }

    pub fn get_effects(&self) -> Vec<crate::EffectMeta> {
        let mut effects = self.generation.effects();
        effects.extend(self.effect_scope().get_effects());
        effects
    }

    pub fn on_update<F, Fut, E>(&self, control: F) -> Result<EffectHandle, GenerationClosed>
    where
        F: Fn(UpdatePreview) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<(), E>> + Send + 'static,
        E: Into<CleanupError> + 'static,
    {
        self.on_update_decision(move |preview| {
            let future = control(preview);
            async move { future.await.map(|()| crate::UpdateDecision::Restart) }
        })
    }

    pub fn config_ref<P: crate::Plugin>(
        &self,
    ) -> Result<crate::ConfigRef<P>, crate::ConfigReadError> {
        let fiber = self
            .context
            .inner
            .registry
            .get(self.id)
            .ok_or(crate::ConfigReadError::Inactive)?;
        let reference = crate::ConfigRef::new(&fiber, &self.generation);
        reference.snapshot()?;
        Ok(reference)
    }

    pub fn on_update_decision<F, Fut, E>(
        &self,
        control: F,
    ) -> Result<EffectHandle, GenerationClosed>
    where
        F: Fn(UpdatePreview) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<crate::UpdateDecision, E>> + Send + 'static,
        E: Into<CleanupError> + 'static,
    {
        let control: Arc<UpdateControl> = Arc::new(move |preview| {
            let future = control(preview);
            Box::pin(async move { future.await.map_err(Into::into) })
        });
        let controls = Arc::downgrade(&self.controls);
        let registration = Arc::new(std::sync::OnceLock::new());
        let committed = registration.clone();
        let cleanup: Cleanup = Box::new(move || {
            Box::pin(async move {
                if let (Some(controls), Some(key)) = (controls.upgrade(), committed.get()) {
                    drop(controls.remove(*key));
                }
                Ok(())
            })
        });
        match self
            .generation
            .register_with("update-control", cleanup, || {
                let key = self.controls.insert(control);
                let _ = registration.set(key);
                Ok::<_, std::convert::Infallible>(())
            }) {
            Ok(((), effect)) => Ok(effect),
            Err(RegistrationError::Closed(error)) => Err(error),
            Err(RegistrationError::Publish(error)) => match error {},
        }
    }

    pub fn publish<S: Service>(
        &self,
        value: Arc<S>,
    ) -> Result<ServicePublication<S>, ResourceError> {
        self.provide_service(Some(value), None, None)
    }

    /// Reserve a service slot even when its value is currently absent.
    /// As in TS, an empty slot still satisfies inject unless its check rejects it.
    pub fn publish_optional<S: Service>(
        &self,
        value: Option<Arc<S>>,
    ) -> Result<ServicePublication<S>, ResourceError> {
        self.provide_service(value, None, None)
    }

    pub fn publish_checked<S, F>(
        &self,
        value: Option<Arc<S>>,
        check: F,
    ) -> Result<ServicePublication<S>, ResourceError>
    where
        S: Service,
        F: Fn(Option<&S>) -> bool + Send + Sync + 'static,
    {
        let check: Arc<crate::service::AvailabilityCheck> = Arc::new(move |value| {
            check(value.as_ref().and_then(|value| value.downcast_ref::<S>()))
        });
        self.provide_service(value, Some(check), None)
    }

    /// Decide inject availability separately for each consuming plugin.
    /// The synchronous check receives its pre-apply Context (identity, extensions
    /// and dependency configuration), and runs without framework locks. A panic
    /// rejects that consumer. Call `refresh` after external check state changes.
    /// Reflective host lookups are independent of inject availability.
    pub fn publish_for<S, F>(
        &self,
        value: Option<Arc<S>>,
        check: F,
    ) -> Result<ServicePublication<S>, ResourceError>
    where
        S: Service,
        F: Fn(Option<&S>, &Context) -> bool + Send + Sync + 'static,
    {
        let check: Arc<crate::service::ConsumerCheck> = Arc::new(move |value, context| {
            check(
                value.as_ref().and_then(|value| value.downcast_ref::<S>()),
                context,
            )
        });
        self.provide_service(value, None, Some(check))
    }

    fn provide_service<S: Service>(
        &self,
        value: Option<Arc<S>>,
        check: Option<Arc<crate::service::AvailabilityCheck>>,
        consumer_check: Option<Arc<crate::service::ConsumerCheck>>,
    ) -> Result<ServicePublication<S>, ResourceError> {
        let inner = &self.context.inner;
        let candidate = {
            let mut catalog = inner.catalog();
            match value {
                Some(value) => catalog
                    .services
                    .candidate(self.service_view.key::<S>(), value),
                None => catalog
                    .services
                    .candidate_optional::<S>(self.service_view.key::<S>(), None),
            }
            .for_owner(self.id)
            .with_check(check)
            .with_consumer_check(consumer_check)
        };
        let (revision, available) = match candidate.evaluate() {
            Ok(evaluation) => evaluation,
            Err(crate::ServiceUpdateError::CheckPanicked) => {
                inner.observations.log(
                    crate::LogLevel::Error,
                    "cordis.service",
                    format!("availability check for {} panicked", S::NAME),
                );
                candidate.unavailable_snapshot()
            }
            Err(error) => return Err(error.into()),
        };
        candidate.commit_availability(revision, available)?;
        let key = candidate.key;
        let occurrence = candidate.occurrence;
        let runtime = Arc::downgrade(inner);
        let resources = Arc::downgrade(&self.resources);
        let readers = candidate.readers.clone();
        let owner = candidate.owner;
        let cleanup: Cleanup = Box::new(move || {
            Box::pin(async move {
                if let Some(inner) = runtime.upgrade() {
                    let resources = resources.upgrade();
                    let (removed, notifications, held) = {
                        let mut catalog = inner.catalog();
                        let removed = catalog.services.withdraw(key, occurrence);
                        let staged = catalog.services.unstage(key, occurrence);
                        let notifications = catalog
                            .services
                            .notifications(removed.iter().map(|entry| entry.key));
                        let held = resources.as_ref().and_then(|resources| {
                            let mut resources = resources.lock().expect("generation resources");
                            let index = resources
                                .services
                                .iter()
                                .position(|entry| entry.occurrence == occurrence)?;
                            Some(resources.services.swap_remove(index))
                        });
                        (removed, notifications, (held, staged))
                    };
                    notifications.notify();
                    readers.drain(owner).await;
                    if let Some(publication) = &removed {
                        crate::Context::from_runtime(inner.clone())
                            .notify_service(publication.change(false));
                        inner
                            .observations
                            .publish(ObservationKind::ServiceVisibility {
                                name: key.name.into(),
                                visible: false,
                            });
                    }
                    drop((removed, held));
                }
                Ok(())
            })
        });
        let (publication, effect) = self.generation.register_with(S::NAME, cleanup, || {
            let mut catalog = inner.catalog();
            let mut resources = self.resources.lock().expect("generation resources");
            let publication = if resources.published {
                let batch = std::slice::from_ref(&candidate);
                catalog
                    .services
                    .validate_batch(batch)
                    .map_err(ResourceError::from)?;
                catalog.services.publish_batch(batch);
                Some(catalog.services.notifications([key]))
            } else {
                catalog
                    .services
                    .stage(&candidate)
                    .map_err(ResourceError::from)?;
                None
            };
            resources.services.push(candidate.clone());
            Ok::<_, ResourceError>(publication)
        })?;
        if let Some(notifications) = publication {
            notifications.notify();
            crate::Context::from_runtime(inner.clone()).notify_service(candidate.change(true));
            inner
                .observations
                .publish(ObservationKind::ServiceVisibility {
                    name: S::NAME.into(),
                    visible: true,
                });
        }
        Ok(ServicePublication::new(self, candidate, effect))
    }

    pub(crate) fn commit<T>(
        &self,
        dependencies: &[BoundDependency],
        expected: &[DependencyTarget],
        mark_active: impl FnOnce() -> T,
    ) -> Result<Option<T>, ApplyCommitError> {
        let inner = &self.context.inner;
        let changes = self.generation.with_open(|| {
            let mut catalog = inner.catalog();
            if !catalog.services.matches(dependencies, expected) {
                return Ok(None);
            }
            let mut resources = self.resources.lock().expect("generation resources");
            catalog.services.validate_batch(&resources.services)?;
            catalog.events.preflight(
                &resources
                    .listeners
                    .iter()
                    .filter_map(|entry| entry.staged.as_ref())
                    .collect::<Vec<_>>(),
            )?;
            catalog.services.publish_batch(&resources.services);
            let keys: Vec<_> = resources
                .services
                .iter()
                .map(|entry| entry.change(true))
                .collect();
            let notifications = catalog
                .services
                .notifications(keys.iter().map(|entry| entry.key));
            let listeners: Vec<_> = resources
                .listeners
                .iter_mut()
                .filter_map(|entry| entry.staged.take())
                .collect();
            let events = resources
                .listeners
                .iter()
                .map(|entry| entry.registration.name)
                .collect::<Vec<_>>();
            let discarded = catalog.events.publish(listeners);
            resources.published = true;
            self.context
                .access
                .as_ref()
                .expect("plugin access")
                .private_events
                .store(false, Ordering::Release);
            // 目录和 Active 状态使用同一提交边界，状态通知由锁外调用方发出。
            let previous = mark_active();
            Ok::<_, ResourceError>(Some((notifications, keys, events, discarded, previous)))
        })??;
        let Some((notifications, keys, events, discarded, previous)) = changes else {
            return Ok(None);
        };
        drop(discarded);
        notifications.notify();
        for key in keys {
            crate::Context::from_runtime(inner.clone()).notify_service(key.clone());
            inner
                .observations
                .publish(ObservationKind::ServiceVisibility {
                    name: key.name.into(),
                    visible: true,
                });
        }
        for event in events {
            inner
                .observations
                .publish(ObservationKind::ListenerRegistration {
                    event: event.into(),
                    registered: true,
                });
        }
        Ok(Some(previous))
    }

    pub(crate) fn retire(&self) {
        if self.generation.is_graceful() {
            self.generation.seal_gate();
        } else {
            self.generation.seal();
        }
        let inner = &self.context.inner;
        let (removed, notifications, events) = {
            let mut catalog = inner.catalog();
            let resources = self.resources.lock().expect("generation resources");
            let removed: Vec<_> = resources
                .services
                .iter()
                .filter_map(|entry| catalog.services.withdraw(entry.key, entry.occurrence))
                .collect();
            for entry in &resources.services {
                catalog.services.unstage(entry.key, entry.occurrence);
            }
            let notifications = catalog
                .services
                .notifications(removed.iter().map(|entry| entry.key));
            let mut events = Vec::new();
            for listener in &resources.listeners {
                let registration = &listener.registration;
                if let Some(retired) = catalog.events.withdraw(&registration.occurrence) {
                    *registration.retired.lock().expect("retired listener") =
                        Some(retired.with_staged(listener.staged.as_ref()));
                    if listener.staged.is_none() {
                        events.push(registration.name);
                    }
                }
            }
            (removed, notifications, events)
        };
        notifications.notify();
        for publication in removed {
            crate::Context::from_runtime(inner.clone()).notify_service(publication.change(false));
            inner
                .observations
                .publish(ObservationKind::ServiceVisibility {
                    name: publication.key.name.into(),
                    visible: false,
                });
        }
        for event in events {
            inner
                .observations
                .publish(ObservationKind::ListenerRegistration {
                    event: event.into(),
                    registered: false,
                });
        }
    }
}

async fn remove_listener(
    inner: &RuntimeInner,
    resources: Option<Arc<Mutex<Resources>>>,
    registration: &Arc<ListenerRegistration>,
) {
    let (retired, staged, visible) = {
        let mut catalog = inner.catalog();
        let held = resources.as_ref().and_then(|resources| {
            let mut resources = resources.lock().expect("generation resources");
            let index = resources
                .listeners
                .iter()
                .position(|entry| Arc::ptr_eq(&entry.registration, registration))?;
            Some(resources.listeners.swap_remove(index))
        });
        let visible = held.as_ref().is_some_and(|entry| entry.staged.is_none());
        let retired = catalog.events.withdraw(&registration.occurrence);
        let publish = retired.is_some() && visible;
        let retired = retired.or_else(|| {
            registration
                .retired
                .lock()
                .expect("retired listener")
                .take()
        });
        let retired = retired.map(|retired| {
            retired.with_staged(held.as_ref().and_then(|held| held.staged.as_ref()))
        });
        (retired, held, publish)
    };
    drop(staged);
    if visible {
        inner
            .observations
            .publish(ObservationKind::ListenerRegistration {
                event: registration.name.into(),
                registered: false,
            });
    }
    if let Some(retired) = retired {
        retired.drain().await;
    }
}
