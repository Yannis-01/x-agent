//! Read-only directory data, separate from dependency bindings and call leases.
use super::{Declaration, ServiceKey, ServiceValue};
use crate::{Context, FiberHandle, FiberId, Service, ServiceRealm, ServiceVisibility};
use std::sync::Arc;

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum ServiceKind {
    Service,
    Accessor,
}

/// An owned data snapshot. Holding it never pins provider resources for calls.
#[derive(Clone)]
pub struct ServiceInfo {
    pub name: &'static str,
    pub rust_type: &'static str,
    pub kind: ServiceKind,
    pub realm: Option<ServiceRealm>,
    pub provider: Option<FiberId>,
    pub published: bool,
    pub available: bool,
    pub(super) declaration: Declaration,
    pub(super) key: ServiceKey,
    pub(super) value: Option<ServiceValue>,
    pub(super) runtime_id: u64,
}
impl ServiceInfo {
    /// A data value, not a service lease. No getter or availability check runs.
    pub fn value<S: Service>(&self) -> Option<Arc<S>> {
        self.value.as_ref()?.clone().downcast().ok()
    }
    pub fn same_position(&self, context: &Context) -> bool {
        self.runtime_id == context.inner.id
            && context.service_view.position(self.declaration) == self.key
    }
    /// Resolve the original owner only in the originating runtime's registry.
    pub fn provider_fiber(&self, context: &Context) -> Option<FiberHandle> {
        if self.runtime_id != context.inner.id {
            return None;
        }
        context
            .inner
            .registry
            .get(self.provider?)
            .map(FiberHandle::from_fiber)
    }
}
impl Context {
    /// Inspect every service position, including other Realms. Inspection does
    /// not grant inject access; choose staged visibility explicitly.
    pub fn service_inventory(&self, visibility: ServiceVisibility) -> Vec<ServiceInfo> {
        self.inner
            .catalog()
            .services
            .inventory(visibility, self.inner.id)
    }
}
