//! 代次资源的登记、原子可见和撤回。

mod observers;

use crate::{
    Context, EffectHandle, FiberId, GenerationCancellation, GenerationClosed, Listener,
    ListenerOptions, Scope, Service, ServicePublishError, ServiceRealm, ServiceRealmError,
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
    sync::{Arc, Mutex},
};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum ResourceError {
    #[error(transparent)]
    Closed(#[from] GenerationClosed),
    #[error(transparent)]
    Service(#[from] ServicePublishError),
    #[error(transparent)]
    Event(#[from] DispatchError),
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
pub struct ApplyContext {
    context: Context,
    id: FiberId,
    generation: Arc<Generation>,
    resources: Arc<Mutex<Resources>>,
    controls: Arc<UpdateControls>,
}

#[derive(Default)]
struct Resources {
    published: bool,
    services: Vec<Publication>,
    listeners: Vec<ListenerResource>,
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

impl Deref for ApplyContext {
    type Target = Context;
    fn deref(&self) -> &Context {
        &self.context
    }
}

impl ApplyContext {
    pub(crate) fn new(
        context: Context,
        id: FiberId,
        generation: Arc<Generation>,
        controls: Arc<UpdateControls>,
    ) -> Self {
        Self {
            context,
            id,
            generation,
            resources: Arc::default(),
            controls,
        }
    }

    pub fn child_scope(&self) -> Self {
        self.with_context(self.context.child_scope())
    }

    pub fn with_scope(&self, scope: Scope) -> Result<Self, DispatchError> {
        Ok(self.with_context(self.context.with_scope(scope)?))
    }

    pub fn with_realm<S: Service>(&self, realm: ServiceRealm) -> Result<Self, ServiceRealmError> {
        Ok(self.with_context(self.context.with_realm::<S>(realm)?))
    }

    pub fn with_intercept<S: Service>(&self, config: impl Any + Send + Sync) -> Self {
        self.with_context(self.context.with_intercept::<S>(config))
    }

    fn with_context(&self, context: Context) -> Self {
        // 派生视图沿用所属 Fiber 和同一代次的登记、发布、清理责任。
        Self {
            context,
            ..self.clone()
        }
    }

    pub fn cancellation(&self) -> GenerationCancellation {
        self.generation.cancellation()
    }

    pub fn is_cancelled(&self) -> bool {
        self.generation.is_cancelled()
    }

    pub async fn cancelled(&self) {
        self.generation.cancelled().await;
    }

    pub fn effect<F, Fut, E>(&self, cleanup: F) -> Result<EffectHandle, GenerationClosed>
    where
        F: FnOnce() -> Fut + Send + 'static,
        Fut: Future<Output = Result<(), E>> + Send + 'static,
        E: Into<CleanupError> + 'static,
    {
        let id = self.id;
        self.generation
            .register("effect", move || in_fiber(id, async { cleanup().await }))
    }

    pub fn on_update<F, Fut, E>(&self, control: F) -> Result<EffectHandle, GenerationClosed>
    where
        F: Fn(UpdatePreview) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<(), E>> + Send + 'static,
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

    pub fn provide<S: Service>(&self, value: Arc<S>) -> Result<EffectHandle, ResourceError> {
        let inner = &self.context.inner;
        let candidate = inner
            .catalog()
            .services
            .candidate(self.service_view.key::<S>(), value);
        let key = candidate.key;
        let occurrence = candidate.occurrence;
        let runtime = Arc::downgrade(inner);
        let resources = Arc::downgrade(&self.resources);
        let cleanup: Cleanup = Box::new(move || {
            Box::pin(async move {
                if let Some(inner) = runtime.upgrade() {
                    let resources = resources.upgrade();
                    let (removed, notifications, held) = {
                        let mut catalog = inner.catalog();
                        let removed = catalog.services.withdraw(key, occurrence);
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
                        (removed, notifications, held)
                    };
                    notifications.notify();
                    if removed.is_some() {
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
                None
            };
            resources.services.push(candidate.clone());
            Ok::<_, ResourceError>(publication)
        })?;
        if let Some(notifications) = publication {
            notifications.notify();
            inner
                .observations
                .publish(ObservationKind::ServiceVisibility {
                    name: S::NAME.into(),
                    visible: true,
                });
        }
        Ok(effect)
    }

    pub fn listen<E: crate::Event>(
        &self,
        options: ListenerOptions,
        listener: Listener<E>,
    ) -> Result<EffectHandle, ResourceError> {
        let inner = &self.context.inner;
        let staged = inner.catalog().events.prepare(
            &self.scope,
            Some(self.id),
            Some(self.cancellation()),
            options,
            &listener,
        )?;
        let registration = Arc::new(ListenerRegistration {
            name: E::NAME,
            occurrence: staged.occurrence(),
            retired: Mutex::new(None),
        });
        let runtime = Arc::downgrade(inner);
        let held = Arc::downgrade(&self.resources);
        let owned = registration.clone();
        let cleanup: Cleanup = Box::new(move || {
            Box::pin(async move {
                if let Some(inner) = runtime.upgrade() {
                    remove_listener(&inner, held.upgrade(), &owned).await;
                }
                Ok(())
            })
        });
        let (outcome, effect) = self.generation.register_with(E::NAME, cleanup, || {
            let mut catalog = inner.catalog();
            let mut resources = self.resources.lock().expect("generation resources");
            let outcome = if resources.published {
                catalog
                    .events
                    .preflight(&[&staged])
                    .map_err(ResourceError::from)?;
                Some(catalog.events.publish(vec![staged]))
            } else {
                resources.listeners.push(ListenerResource {
                    staged: Some(staged),
                    registration: registration.clone(),
                });
                return Ok(None);
            };
            resources.listeners.push(ListenerResource {
                staged: None,
                registration: registration.clone(),
            });
            Ok::<_, ResourceError>(outcome)
        })?;
        if let Some(discarded) = outcome {
            drop(discarded);
            inner
                .observations
                .publish(ObservationKind::ListenerRegistration {
                    event: E::NAME.into(),
                    registered: true,
                });
        }
        Ok(effect.reject_wait(move || registration.occurrence.is_invoking()))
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
            if catalog.services.resolve(dependencies) != expected {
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
            let keys: Vec<_> = resources.services.iter().map(|entry| entry.key).collect();
            let notifications = catalog.services.notifications(keys.iter().copied());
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
        self.generation.seal();
        let inner = &self.context.inner;
        let (removed, notifications, events) = {
            let mut catalog = inner.catalog();
            let resources = self.resources.lock().expect("generation resources");
            let removed: Vec<_> = resources
                .services
                .iter()
                .filter_map(|entry| catalog.services.withdraw(entry.key, entry.occurrence))
                .collect();
            let notifications = catalog
                .services
                .notifications(removed.iter().map(|entry| entry.key));
            let mut events = Vec::new();
            for listener in &resources.listeners {
                let registration = &listener.registration;
                if let Some(retired) = catalog.events.withdraw(&registration.occurrence) {
                    *registration.retired.lock().expect("retired listener") = Some(retired);
                    if listener.staged.is_none() {
                        events.push(registration.name);
                    }
                }
            }
            (removed, notifications, events)
        };
        notifications.notify();
        for publication in removed {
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
