//! Explicit runtime-lifetime pins, independent of raw Arc value snapshots.
use super::{Publication, Service, ServiceLookupError, bindings::LeaseGuard};
use crate::{
    Context, FiberId,
    wait_graph::{WaitEdge, WaitNode},
};
use std::{future::Future, ops::Deref, sync::Arc};

impl LeaseGuard {
    pub(crate) fn invoke<R>(&self, callback: impl FnOnce() -> R) -> R {
        let _edge = WaitEdge::mandatory(WaitNode::current(), self.node());
        crate::execution::in_node_sync(self.node(), callback)
    }
    pub(crate) async fn invoke_async<F: Future>(&self, future: F) -> F::Output {
        let _edge = WaitEdge::mandatory(WaitNode::current(), self.node());
        crate::execution::in_node(self.node(), future).await
    }
}

/// Keeps one exact service occurrence alive until every clone is dropped.
/// Retiring its provider rejects new leases, then waits for existing pins.
/// Do not await provider disposal while retaining an unrelated idle pin: release
/// that pin first. Use `call`/`call_async` for lifecycle-recursion attribution.
pub struct ServiceLease<S: Service> {
    value: Arc<S>,
    guard: Arc<LeaseGuard>,
    provider: Option<FiberId>,
}
impl<S: Service> Clone for ServiceLease<S> {
    fn clone(&self) -> Self {
        Self {
            value: self.value.clone(),
            guard: self.guard.clone(),
            provider: self.provider,
        }
    }
}
impl<S: Service> Deref for ServiceLease<S> {
    type Target = S;
    fn deref(&self) -> &S {
        &self.value
    }
}
impl<S: Service> ServiceLease<S> {
    pub(crate) fn new(publication: &Publication) -> Result<Self, ServiceLookupError> {
        let guard = publication.pin()?;
        let value = publication.value::<S>()?;
        Ok(Self {
            value,
            guard,
            provider: publication.owner,
        })
    }
    pub(crate) fn snapshot(
        value: Arc<S>,
        guard: Arc<LeaseGuard>,
        provider: Option<FiberId>,
    ) -> Self {
        Self {
            value,
            guard,
            provider,
        }
    }
    pub fn provider(&self) -> Option<FiberId> {
        self.provider
    }
    pub fn call<R>(&self, callback: impl FnOnce(&S) -> R) -> R {
        self.guard.invocation().invoke(|| callback(&self.value))
    }
    pub async fn call_async<'a, F, Fut, R>(&'a self, callback: F) -> R
    where
        F: FnOnce(&'a S) -> Fut,
        Fut: Future<Output = R>,
    {
        self.guard
            .invocation()
            .invoke_async(async { callback(&self.value).await })
            .await
    }
}

impl Context {
    /// Live catalog lookup independent of inject bindings; grants no publication control.
    pub fn lease_visible<S: Service>(&self) -> Result<ServiceLease<S>, ServiceLookupError> {
        let publication = self
            .inner
            .catalog()
            .services
            .publication::<S>(self.service_view.key::<S>(), true)?;
        ServiceLease::new(&publication)
    }
    /// Resolve from the declared generation view, or the host's visible catalog.
    pub fn lease<S: Service>(&self) -> Result<ServiceLease<S>, ServiceLookupError> {
        let publication = self.service_publication::<S>()?;
        ServiceLease::new(&publication)
    }
    pub(crate) fn service_publication<S: Service>(
        &self,
    ) -> Result<Publication, ServiceLookupError> {
        let key = self.service_view.key::<S>();
        match &self.access {
            Some(access) => access.publication::<S>(key),
            None => self.inner.catalog().services.publication::<S>(key, true),
        }
    }
}
