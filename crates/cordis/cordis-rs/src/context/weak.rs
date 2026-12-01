//! Keep registration metadata without making the runtime own itself.
use super::{Context, Extensions};
use crate::{
    EventScope, lifecycle::FiberId, resources::RunAccess, runtime::RuntimeInner,
    service::ServiceView,
};
use std::sync::{Arc, Weak};

#[derive(Clone)]
pub(crate) struct WeakContext {
    view: super::ContextView,
    inner: Weak<RuntimeInner>,
    service_view: ServiceView,
    scope: EventScope,
    event_namespace: u64,
    routing: crate::EventRouting,
    extensions: Arc<Extensions>,
    base_url: Option<Arc<str>>,
    fiber_id: Option<FiberId>,
    access: Option<Weak<RunAccess>>,
}

impl WeakContext {
    pub(crate) fn new(context: &Context) -> Self {
        Self {
            view: context.view.clone(),
            inner: Arc::downgrade(&context.inner),
            service_view: context.service_view.clone(),
            scope: context.scope.clone(),
            event_namespace: context.event_namespace,
            routing: context.routing.clone(),
            extensions: context.extensions.clone(),
            base_url: context.base_url.clone(),
            fiber_id: context.fiber_id,
            access: context.access.as_ref().map(Arc::downgrade),
        }
    }

    pub(crate) fn upgrade(&self) -> Option<Context> {
        // An expired plugin view must never become an unrestricted host view.
        let access = match &self.access {
            Some(access) => Some(access.upgrade()?),
            None => None,
        };
        Some(Context {
            view: self.view.clone(),
            inner: self.inner.upgrade()?,
            service_view: self.service_view.clone(),
            scope: self.scope.clone(),
            event_namespace: self.event_namespace,
            routing: self.routing.clone(),
            extensions: self.extensions.clone(),
            base_url: self.base_url.clone(),
            fiber_id: self.fiber_id,
            access,
        })
    }
}

impl std::fmt::Debug for WeakContext {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WeakContext")
            .field("fiber", &self.fiber_id)
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
#[path = "../../tests/unit/context/weak.rs"]
mod tests;
