//! 根 Context 与派生视图独立选择 Event Scope 和 Service Realm。

use crate::effect::Generation;
use crate::event::{DispatchError, EventDispatch};
use crate::lifecycle::{FiberId, UpdateControls};
use crate::observation::ObservationKind;
use crate::resources::ApplyContext;
use crate::runtime::RuntimeInner;
use crate::service::{BoundDependency, DependencyTarget, DependencyWatch, ServiceView};
use crate::{
    Event, InjectSpec, Routing, Scope, Service, ServiceLookupError, ServiceRealm, ServiceRealmError,
};
use std::sync::Arc;

#[derive(Clone)]
pub struct Context {
    pub(crate) inner: Arc<RuntimeInner>,
    pub(crate) service_view: ServiceView,
    pub(crate) scope: Scope,
}

impl Context {
    pub(crate) fn root(inner: Arc<RuntimeInner>) -> Self {
        let scope = inner.catalog().events.root_scope();
        let service_view = ServiceView::root(inner.id);
        Self {
            inner,
            service_view,
            scope,
        }
    }

    pub(crate) fn inner(&self) -> &RuntimeInner {
        &self.inner
    }

    pub fn scope(&self) -> &Scope {
        &self.scope
    }

    pub(crate) fn fresh_scope(&self) -> Result<Self, DispatchError> {
        let scope = self.inner.catalog().events.child_scope(&self.scope)?;
        Ok(Self {
            scope,
            ..self.clone()
        })
    }

    pub fn child_scope(&self) -> Self {
        self.fresh_scope()
            .expect("current Context stores a valid Scope")
    }

    pub fn with_scope(&self, scope: Scope) -> Result<Self, DispatchError> {
        self.inner.catalog().events.validate_scope(&scope)?;
        Ok(Self {
            scope,
            ..self.clone()
        })
    }

    pub fn new_realm<S: Service>(&self) -> ServiceRealm {
        self.service_view
            .new_realm::<S>(self.inner.allocate_realm_id())
    }

    pub fn with_realm<S: Service>(&self, realm: ServiceRealm) -> Result<Self, ServiceRealmError> {
        let service_view = self.service_view.with_realm::<S>(realm)?;
        Ok(Self {
            service_view,
            ..self.clone()
        })
    }

    pub fn try_service<S: Service>(&self) -> Result<Arc<S>, ServiceLookupError> {
        self.inner
            .catalog()
            .services
            .lookup::<S>(self.service_view.key::<S>())
    }

    pub(crate) fn bind(&self, spec: &InjectSpec) -> Vec<BoundDependency> {
        self.service_view.bind(spec)
    }

    pub(crate) fn resolve(&self, dependencies: &[BoundDependency]) -> Vec<DependencyTarget> {
        self.inner.catalog().services.resolve(dependencies)
    }

    pub(crate) fn watch(&self, dependencies: &[BoundDependency]) -> ServiceWatch {
        let watch = self.inner.catalog().services.subscribe(dependencies);
        ServiceWatch {
            inner: Arc::clone(&self.inner),
            watch,
        }
    }

    pub(crate) fn new_apply(
        &self,
        id: FiberId,
        generation: Arc<Generation>,
        controls: Arc<UpdateControls>,
    ) -> ApplyContext {
        ApplyContext::new(self.clone(), id, generation, controls)
    }
}

pub(crate) struct ServiceWatch {
    inner: Arc<RuntimeInner>,
    watch: DependencyWatch,
}

impl ServiceWatch {
    pub(crate) async fn changed(&mut self) -> bool {
        self.watch.changed().await
    }
}

impl Drop for ServiceWatch {
    fn drop(&mut self) {
        self.inner.catalog().services.unsubscribe(&self.watch);
    }
}

impl Context {
    pub fn with_intercept<S: Service>(&self, config: impl std::any::Any + Send + Sync) -> Self {
        let service_view = self.service_view.with_intercept::<S>(config);
        Self {
            service_view,
            ..self.clone()
        }
    }

    pub fn intercepts<S: Service, T: std::any::Any + Send + Sync>(&self) -> Vec<Arc<T>> {
        self.service_view.intercepts::<S, T>()
    }

    pub async fn emit<E: Event>(
        &self,
        routing: Routing,
        args: E::Args,
    ) -> Result<(), DispatchError> {
        let dispatch = self.dispatch::<E>(routing)?;
        self.observe_dispatch::<E, _>(dispatch.emit(args).await)
    }

    pub async fn emit_parallel<E: Event>(
        &self,
        routing: Routing,
        args: E::Args,
    ) -> Result<(), DispatchError> {
        let dispatch = self.dispatch::<E>(routing)?;
        self.observe_dispatch::<E, _>(dispatch.emit_parallel(args).await)
    }

    pub async fn query<E: Event>(
        &self,
        routing: Routing,
        args: E::Args,
    ) -> Result<Option<E::Output>, DispatchError> {
        let dispatch = self.dispatch::<E>(routing)?;
        self.observe_dispatch::<E, _>(dispatch.query(args).await)
    }

    pub async fn waterfall<E, F, Fut>(
        &self,
        routing: Routing,
        args: E::Args,
        terminal: F,
    ) -> Result<E::Output, DispatchError>
    where
        E: Event,
        F: FnOnce(E::Args) -> Fut + Send + 'static,
        Fut: std::future::Future<Output = Result<E::Output, crate::CallbackError>> + Send + 'static,
    {
        let dispatch = self.dispatch::<E>(routing)?;
        self.observe_dispatch::<E, _>(dispatch.waterfall(args, terminal).await)
    }

    fn dispatch<E: Event>(&self, routing: Routing) -> Result<EventDispatch<E>, DispatchError> {
        let result = self.inner.catalog().events.dispatch::<E>(routing);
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
}
