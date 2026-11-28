//! Typed object tracking; context travels with nested views, never in a global.
use crate::{Context, ServiceLookupError};
use std::{
    future::Future,
    sync::{Arc, Weak},
};

#[derive(Clone)]
pub struct TraceContext {
    caller: Context,
    definition: Context,
}
impl TraceContext {
    pub fn caller(&self) -> &Context {
        &self.caller
    }
    pub fn definition(&self) -> &Context {
        &self.definition
    }
    /// Route service-created effects to the calling plugin's exact generation,
    /// the native purpose of a Service.tracker property pointing at `ctx`.
    pub fn new_resource_group(
        &self,
        label: impl Into<Arc<str>>,
    ) -> Result<crate::ResourceGroup, crate::GenerationClosed> {
        let generation = self
            .caller
            .access
            .as_ref()
            .and_then(|access| access.generation().upgrade())
            .ok_or(crate::GenerationClosed)?;
        let owner = self.caller.fiber().ok_or(crate::GenerationClosed)?.id();
        crate::ResourceGroup::create(
            &generation,
            Arc::downgrade(&generation),
            Arc::from([Arc::downgrade(&generation)]),
            self.caller.inner.executor.clone(),
            owner,
            label,
        )
    }
    fn check(&self) -> Result<(), ServiceLookupError> {
        if self.caller.access.as_ref().is_some_and(|access| {
            access
                .generation()
                .upgrade()
                .is_none_or(|generation| generation.is_closed())
        }) {
            return Err(ServiceLookupError::InactiveContext);
        }
        Ok(())
    }
}

/// A tracked application object. Plain new() supplies metadata only;
/// ServiceRef::trace also guards provider resources during each invocation.
pub struct Traceable<T: ?Sized> {
    value: Arc<T>,
    context: TraceContext,
    publication: Option<super::Publication>,
    authority: Option<Weak<crate::effect::Generation>>,
}
impl<T: ?Sized> Clone for Traceable<T> {
    fn clone(&self) -> Self {
        Self {
            value: self.value.clone(),
            context: self.context.clone(),
            publication: self.publication.clone(),
            authority: self.authority.clone(),
        }
    }
}
impl<T: ?Sized> Traceable<T> {
    pub fn new(value: Arc<T>, definition: Context) -> Self {
        Self {
            value,
            context: TraceContext {
                caller: definition.clone(),
                definition,
            },
            publication: None,
            authority: None,
        }
    }
    pub(crate) fn service(
        value: Arc<T>,
        publication: super::Publication,
        caller: Context,
        definition: Context,
        authority: Option<Weak<crate::effect::Generation>>,
    ) -> Self {
        Self {
            value,
            context: TraceContext { caller, definition },
            publication: Some(publication),
            authority,
        }
    }
    fn check(&self) -> Result<(), ServiceLookupError> {
        self.context.check()?;
        if self.authority.as_ref().is_some_and(|authority| {
            authority
                .upgrade()
                .is_none_or(|generation| generation.is_closed())
        }) {
            return Err(ServiceLookupError::InactiveContext);
        }
        Ok(())
    }
    pub fn context(&self) -> &TraceContext {
        &self.context
    }
    /// Inspect the original data object without changing the tracking view.
    pub fn original(&self) -> &Arc<T> {
        &self.value
    }
    pub fn call<R>(
        &self,
        callback: impl FnOnce(&T, &TraceContext) -> R,
    ) -> Result<R, ServiceLookupError> {
        self.check()?;
        let guard = self
            .publication
            .as_ref()
            .map(super::Publication::pin)
            .transpose()?;
        Ok(match guard {
            Some(guard) => guard.invoke(|| callback(&self.value, &self.context)),
            None => callback(&self.value, &self.context),
        })
    }
    pub async fn call_async<R, F: Future<Output = R>>(
        &self,
        callback: impl FnOnce(Arc<T>, TraceContext) -> F,
    ) -> Result<R, ServiceLookupError> {
        self.check()?;
        let guard = self
            .publication
            .as_ref()
            .map(super::Publication::pin)
            .transpose()?;
        Ok(match guard {
            Some(guard) => {
                guard
                    .invoke_async(async {
                        callback(self.value.clone(), self.context.clone()).await
                    })
                    .await
            }
            None => callback(self.value.clone(), self.context.clone()).await,
        })
    }
    /// Read a nested property or returned object and retain caller/definition.
    /// Getters/setters are ordinary typed callbacks passed to call/call_async.
    pub fn map<U: ?Sized>(
        &self,
        callback: impl FnOnce(&T, &TraceContext) -> Arc<U>,
    ) -> Result<Traceable<U>, ServiceLookupError> {
        Ok(Traceable {
            value: self.call(callback)?,
            context: self.context.clone(),
            publication: self.publication.clone(),
            authority: self.authority.clone(),
        })
    }
}

/// Rebind a tracked object to a caller without nesting wrappers or changing its
/// definition site. Rust names the property/call explicitly instead of Proxy.
pub fn get_traceable<T: ?Sized>(caller: &Context, value: &Traceable<T>) -> Traceable<T> {
    Traceable {
        value: value.value.clone(),
        publication: value.publication.clone(),
        authority: value.authority.clone(),
        context: TraceContext {
            caller: caller.clone(),
            definition: value.context.definition.clone(),
        },
    }
}
