//! 根 Context 与派生视图独立选择 EventScope 和 ServiceRealm。

use crate::effect::Generation;
use crate::event::{DispatchError, EventDispatch};
use crate::lifecycle::{FiberId, UpdateControls};
use crate::observation::ObservationKind;
use crate::resources::PluginRunContext;
use crate::runtime::RuntimeInner;
use crate::service::{BoundDependency, DependencyTarget, DependencyWatch, ServiceView};
use crate::{
    Event, EventRouting, EventScope, InjectSpec, Service, ServiceLookupError, ServiceRealm,
    ServiceRealmError,
};
use std::{
    any::{Any, TypeId},
    collections::HashMap,
    sync::Arc,
};

type Extensions = HashMap<TypeId, Arc<dyn Any + Send + Sync>>;
mod events;
mod view;
mod weak;
pub use view::{ContextView, ContextViewId};
pub(crate) use weak::WeakContext;

#[derive(Clone)]
pub struct Context {
    pub(crate) view: ContextView,
    pub(crate) inner: Arc<RuntimeInner>,
    pub(crate) service_view: ServiceView,
    pub(crate) scope: EventScope,
    pub(crate) event_namespace: u64,
    pub(crate) routing: EventRouting,
    extensions: Arc<Extensions>,
    base_url: Option<Arc<str>>,
    fiber_id: Option<FiberId>,
    pub(crate) access: Option<Arc<crate::resources::RunAccess>>,
}

impl Context {
    /// Published listener and check metadata in the selected event namespace.
    /// This takes no callback claims and excludes private startup candidates.
    pub fn event_listeners(&self) -> Vec<crate::ListenerInfo> {
        self.inner.catalog().events.inventory(self.event_namespace)
    }
    pub(crate) fn from_runtime(inner: Arc<RuntimeInner>) -> Self {
        let scope = inner.catalog().events.root_event_scope();
        let service_view = ServiceView::root(inner.id);
        Self {
            view: inner.root_view.clone(),
            inner,
            service_view,
            scope,
            event_namespace: 0,
            routing: EventRouting::Broadcast,
            extensions: Arc::default(),
            base_url: None,
            fiber_id: None,
            access: None,
        }
    }

    pub(crate) fn inner(&self) -> &RuntimeInner {
        &self.inner
    }

    pub fn event_scope(&self) -> &EventScope {
        &self.scope
    }

    /// Return the runtime's root view, without the caller's local overrides.
    pub fn root(&self) -> Self {
        Self::from_runtime(self.inner.clone())
    }

    pub fn extend<T: Any + Send + Sync>(&self, value: T) -> Self {
        let mut child = self.clone();
        Arc::make_mut(&mut child.extensions).insert(TypeId::of::<T>(), Arc::new(value));
        child.refresh_view();
        child
    }

    pub fn extension<T: Any + Send + Sync>(&self) -> Option<Arc<T>> {
        self.extensions
            .get(&TypeId::of::<T>())?
            .clone()
            .downcast()
            .ok()
    }

    pub fn with_base_url(&self, value: impl Into<Arc<str>>) -> Self {
        self.derived(Self {
            base_url: Some(value.into()),
            ..self.clone()
        })
    }

    pub fn base_url(&self) -> Option<&str> {
        self.base_url.as_deref()
    }

    pub fn fiber(&self) -> Option<crate::FiberHandle> {
        self.inner
            .registry
            .get(self.fiber_id?)
            .map(crate::FiberHandle::from_fiber)
    }

    pub(crate) fn for_fiber(&self, id: FiberId) -> Self {
        self.derived(Self {
            fiber_id: Some(id),
            ..self.clone()
        })
    }

    pub(crate) fn try_with_child_event_scope(&self) -> Result<Self, DispatchError> {
        let scope = self
            .inner
            .catalog()
            .events
            .new_child_event_scope(&self.scope)?;
        Ok(self.derived(Self {
            scope,
            ..self.clone()
        }))
    }

    pub fn with_child_event_scope(&self) -> Self {
        self.try_with_child_event_scope()
            .expect("current Context stores a valid EventScope")
    }

    pub fn with_event_scope(&self, scope: EventScope) -> Result<Self, DispatchError> {
        self.inner.catalog().events.validate_event_scope(&scope)?;
        Ok(self.derived(Self {
            scope,
            ..self.clone()
        }))
    }

    /// Derive a dispatch view without changing listener scope or resource ownership.
    /// Ordinary dispatch defaults to TS's unfiltered broadcast; explicit routing
    /// is checked when the event is dispatched, before any callback runs.
    pub fn with_event_routing(&self, routing: EventRouting) -> Self {
        self.derived(Self {
            routing,
            ..self.clone()
        })
    }

    pub fn new_realm<S: Service>(&self) -> ServiceRealm {
        self.service_view
            .new_realm::<S>(self.inner.allocate_realm_id())
    }

    pub fn new_event_namespace(&self) -> crate::EventNamespace {
        crate::EventNamespace {
            runtime_id: self.inner.id,
            identity: self.inner.allocate_realm_id(),
        }
    }

    pub fn with_event_namespace(
        &self,
        namespace: crate::EventNamespace,
    ) -> Result<Self, DispatchError> {
        if namespace.runtime_id != self.inner.id {
            return Err(DispatchError::ForeignRuntime);
        }
        Ok(self.derived(Self {
            event_namespace: namespace.identity,
            ..self.clone()
        }))
    }

    pub fn with_realm<S: Service>(&self, realm: ServiceRealm) -> Result<Self, ServiceRealmError> {
        let service_view = self.service_view.with_realm::<S>(realm)?;
        Ok(self.derived(Self {
            service_view,
            ..self.clone()
        }))
    }

    pub fn lookup_service<S: Service>(&self) -> Result<Arc<S>, ServiceLookupError> {
        self.inner
            .catalog()
            .services
            .lookup::<S>(self.service_view.key::<S>())
    }

    pub(crate) fn bound_service<S: Service>(&self) -> Result<Arc<S>, ServiceLookupError> {
        self.get::<S>().map(|service| service.value_snapshot())
    }

    /// Inspect the directory without checking the caller's declared dependencies.
    /// Including staged publications never makes them available for injection.
    pub fn peek_service<S: Service>(
        &self,
        visibility: crate::ServiceVisibility,
    ) -> Result<Option<Arc<S>>, ServiceLookupError> {
        match self.inner.catalog().services.peek::<S>(
            self.service_view.key::<S>(),
            visibility == crate::ServiceVisibility::Published,
        ) {
            Ok(value) => Ok(Some(value)),
            Err(ServiceLookupError::Missing { .. }) => Ok(None),
            Err(error) => Err(error),
        }
    }

    pub(crate) fn bind(&self, spec: &InjectSpec) -> Vec<BoundDependency> {
        self.service_view.bind(spec)
    }

    pub(crate) fn resolve(
        &self,
        consumer: FiberId,
        dependencies: &[BoundDependency],
    ) -> Vec<DependencyTarget> {
        let (mut targets, checks) = {
            let catalog = self.inner.catalog();
            let targets = catalog.services.resolve(dependencies);
            let checks = catalog.services.consumer_checks(&targets);
            (targets, checks)
        };
        if !checks.is_empty() {
            let mut caller = self.for_fiber(consumer);
            // This is a pre-apply view: it cannot borrow a parent's dependency bindings.
            caller.access = None;
            caller.service_view = caller.service_view.with_dependency_config(dependencies);
            crate::lifecycle::in_fiber_sync(consumer, || {
                for (index, publication) in checks {
                    let (accepted, revision) = publication.check_consumer(&caller);
                    targets[index].accepted = accepted;
                    targets[index].check_revision = Some(revision);
                }
            });
        }
        targets
    }

    pub(crate) fn watch(&self, dependencies: &[BoundDependency]) -> ServiceWatch {
        let watch = self.inner.catalog().services.subscribe(dependencies);
        ServiceWatch {
            inner: Arc::clone(&self.inner),
            watch,
            unsubscribe: crate::service::ServiceStore::unsubscribe,
        }
    }

    #[cfg(feature = "loader")]
    pub(crate) fn watch_service_changes(
        &self,
        dependencies: &[BoundDependency],
    ) -> ServiceChangeWatch {
        let watch = self
            .inner
            .catalog()
            .services
            .subscribe_changes(dependencies);
        ServiceChangeWatch {
            inner: Arc::clone(&self.inner),
            watch,
            unsubscribe: crate::service::ServiceStore::unsubscribe_changes,
        }
    }

    pub(crate) fn new_scope(
        &self,
        id: FiberId,
        generation: Arc<Generation>,
        controls: Arc<UpdateControls>,
        dependencies: &[BoundDependency],
        expected: &[DependencyTarget],
    ) -> PluginRunContext {
        let bindings = self
            .inner
            .catalog()
            .services
            .capture(id, dependencies, expected);
        let mut context = self.clone();
        context.service_view = context.service_view.with_dependency_config(dependencies);
        PluginRunContext::new(context, id, generation, controls, Arc::new(bindings))
    }
}

pub(crate) struct ServiceWatch {
    inner: Arc<RuntimeInner>,
    watch: DependencyWatch,
    unsubscribe: fn(&mut crate::service::ServiceStore, &DependencyWatch),
}

impl ServiceWatch {
    pub(crate) async fn changed(&mut self) -> bool {
        self.watch.changed().await
    }
}

impl Drop for ServiceWatch {
    fn drop(&mut self) {
        (self.unsubscribe)(&mut self.inner.catalog().services, &self.watch);
    }
}

// The same guard unsubscribes from the index it was admitted to. Value changes
// remain separate from dependency availability and never restart native apply.
#[cfg(feature = "loader")]
pub(crate) type ServiceChangeWatch = ServiceWatch;

impl Context {
    pub fn with_intercept<S: Service>(&self, config: impl std::any::Any + Send + Sync) -> Self {
        let service_view = self.service_view.with_intercept::<S>(config);
        self.derived(Self {
            service_view,
            ..self.clone()
        })
    }

    pub fn intercepts<S: Service, T: std::any::Any + Send + Sync>(&self) -> Vec<Arc<T>> {
        self.service_view.intercepts::<S, T>()
    }

    pub async fn notify_serial<E: Event>(
        &self,
        routing: EventRouting,
        args: E::Args,
    ) -> Result<(), DispatchError> {
        let (dispatch, args) =
            self.prepare_checked_dispatch::<E>(routing, args, crate::DispatchMode::NotifySerial)?;
        self.observe_dispatch::<E, _>(dispatch.notify_serial(args).await)
    }

    pub async fn query<E: Event>(
        &self,
        routing: EventRouting,
        args: E::Args,
    ) -> Result<Option<E::Output>, DispatchError> {
        let (dispatch, args) =
            self.prepare_checked_dispatch::<E>(routing, args, crate::DispatchMode::Serial)?;
        self.observe_dispatch::<E, _>(dispatch.query(args).await)
    }

    pub async fn query_with<E: Event>(
        &self,
        routing: EventRouting,
        args: E::Args,
        predicate: impl Fn(&E::Output) -> bool,
    ) -> Result<Option<E::Output>, DispatchError> {
        let (dispatch, args) =
            self.prepare_checked_dispatch::<E>(routing, args, crate::DispatchMode::Serial)?;
        self.observe_dispatch::<E, _>(dispatch.query_with(args, predicate).await)
    }
    pub fn query_sync_with<E: Event>(
        &self,
        routing: EventRouting,
        args: E::Args,
        predicate: impl Fn(&E::Output) -> bool,
    ) -> Result<Option<E::Output>, DispatchError> {
        let (dispatch, args) =
            self.prepare_checked_dispatch::<E>(routing, args, crate::DispatchMode::Bail)?;
        self.observe_dispatch::<E, _>(dispatch.query_sync_with(args, predicate))
    }

    pub fn waterfall<E, F, Fut>(
        &self,
        args: E::Args,
        terminal: F,
    ) -> impl std::future::Future<Output = Result<E::Output, DispatchError>>
    + Send
    + 'static
    + use<E, F, Fut>
    where
        E: Event,
        F: Fn(E::Args) -> Fut + Send + Sync + 'static,
        Fut: std::future::Future<Output = Result<E::Output, crate::CallbackError>> + Send + 'static,
    {
        let call = self
            .dispatch::<E>(self.routing.clone(), args, crate::DispatchMode::Waterfall)
            .map(|dispatch| dispatch.waterfall(terminal));
        let context = self.clone();
        async move { context.observe_dispatch::<E, _>(call?.await) }
    }

    pub fn select<E: Event>(
        &self,
        routing: EventRouting,
    ) -> Result<EventDispatch<E>, DispatchError> {
        let result = (|| {
            let local = self.staged_listeners();
            let catalog = self.inner.catalog();
            let policies =
                catalog
                    .events
                    .dispatch_policies::<E>(self.event_namespace, &routing, &local)?;
            let mut dispatch = catalog.events.dispatch_with_local::<E>(
                self.event_namespace,
                routing.clone(),
                &local,
            )?;
            dispatch.1 = Some(crate::event::DispatchChecks::new(
                self.clone(),
                routing,
                policies,
            ));
            Ok(dispatch)
        })();
        if result.is_err() {
            self.inner
                .observations
                .publish(ObservationKind::DispatchCompleted {
                    event: E::NAME.into(),
                    succeeded: false,
                });
        }
        result
    }

    /// Run dispatch checks now, then select listeners, returning the snapshot
    /// and checked arguments separately. The native snapshot accepts new arguments
    /// and modes, so invocation checks them again. For one checked commit followed
    /// by notification, use dispatch(), which binds both arguments and mode.
    /// `mode` describes only this precheck, as reported to the checks.
    /// Selecting a snapshot does not claim listeners or extend their lifetime.
    pub fn prepare_dispatch<E: Event>(
        &self,
        routing: EventRouting,
        args: E::Args,
        mode: crate::DispatchMode,
    ) -> Result<(EventDispatch<E>, E::Args), DispatchError> {
        let result = (|| {
            let policies = {
                let local = self.staged_listeners();
                let catalog = self.inner.catalog();
                catalog
                    .events
                    .dispatch_policies::<E>(self.event_namespace, &routing, &local)?
            };
            let checks =
                crate::event::DispatchChecks::<E>::new(self.clone(), routing.clone(), policies);
            let args = checks.run(mode, args)?;
            // A check may register a listener. Select after the check, as TS does.
            let local = self.staged_listeners();
            let mut dispatch = self.inner.catalog().events.dispatch_with_local::<E>(
                self.event_namespace,
                routing,
                &local,
            )?;
            dispatch.1 = Some(checks);
            Ok((dispatch, args))
        })();
        if result.is_err() {
            self.inner
                .observations
                .publish(ObservationKind::DispatchCompleted {
                    event: E::NAME.into(),
                    succeeded: false,
                });
        }
        result
    }

    // Used only while immediately binding checked arguments and mode to a
    // Dispatch, or invoking a native operation with those exact arguments.
    pub(crate) fn prepare_checked_dispatch<E: Event>(
        &self,
        routing: EventRouting,
        args: E::Args,
        mode: crate::DispatchMode,
    ) -> Result<(EventDispatch<E>, E::Args), DispatchError> {
        let (mut dispatch, args) = self.prepare_dispatch::<E>(routing, args, mode)?;
        if let Some(checks) = &mut dispatch.1 {
            checks.clear();
        }
        Ok((dispatch, args))
    }

    fn observe_dispatch<E: Event, T>(
        &self,
        result: Result<T, DispatchError>,
    ) -> Result<T, DispatchError> {
        self.inner
            .observations
            .publish(ObservationKind::DispatchCompleted {
                event: E::NAME.into(),
                succeeded: result.is_ok(),
            });
        result
    }

    pub(crate) fn staged_listeners(&self) -> Vec<crate::event::StagedListener> {
        self.access
            .as_ref()
            .map_or_else(Vec::new, |access| access.staged_listeners())
    }
}
