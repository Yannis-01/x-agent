//! Explicit caller binding and typed intercept resolution for native services.
use super::{Service, ServiceLookupError};
use crate::{Context, FiberId, effect::Generation};
use std::sync::{Arc, Weak};

/// A service chooses its configuration representation and deterministic merge.
/// The framework always applies base -> ancestor -> descendant -> explicit head.
pub trait InterceptedService: Service {
    type Config;
    type Intercept: Send + Sync + 'static;
    fn merge(config: &mut Self::Config, layer: &Self::Intercept);
}

/// Typed native counterpart of a callable Service's invocation protocol.
pub trait InvocableService: Service {
    type Args: Send + 'static;
    type Output: Send + 'static;
    fn invoke(
        &self,
        caller: Context,
        args: Self::Args,
    ) -> impl std::future::Future<Output = Self::Output> + Send;
}

/// An explicit typed overlay may wrap, replace or delegate the base invocation.
pub trait ServiceExtension<S: InvocableService>: Send + Sync + 'static {
    fn invoke(
        &self,
        base: &S,
        caller: Context,
        args: S::Args,
    ) -> impl std::future::Future<Output = S::Output> + Send;
}

#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
#[error("intercept for {service} uses {actual}, expected {expected}")]
pub struct InterceptError {
    pub service: &'static str,
    pub expected: &'static str,
    pub actual: &'static str,
}

#[derive(Debug, thiserror::Error)]
pub enum ServiceCallError {
    #[error(transparent)]
    Lookup(#[from] ServiceLookupError),
    #[error(transparent)]
    Intercept(#[from] InterceptError),
}

pub struct ServiceRef<S: Service> {
    value: Arc<S>,
    publication: super::Publication,
    caller: Context,
    provider: Option<FiberId>,
    generation: Option<Weak<Generation>>,
}
impl<S: Service> Clone for ServiceRef<S> {
    fn clone(&self) -> Self {
        Self {
            value: self.value.clone(),
            publication: self.publication.clone(),
            caller: self.caller.clone(),
            provider: self.provider,
            generation: self.generation.clone(),
        }
    }
}
impl<S: Service> ServiceRef<S> {
    /// Replace the visible value while retaining its exact provider and caller.
    pub fn with_value(mut self, value: Arc<S>) -> Self {
        self.value = value;
        self
    }
    pub(crate) fn value_snapshot(&self) -> Arc<S> {
        self.value.clone()
    }
    pub(crate) fn for_caller(mut self, caller: Context) -> Self {
        self.generation = caller.access.as_ref().map(|access| access.generation());
        self.caller = caller;
        self
    }
    pub(crate) fn into_lease(self) -> Result<super::ServiceLease<S>, ServiceLookupError> {
        self.check()?;
        Ok(super::ServiceLease::snapshot(
            self.value,
            self.publication.pin()?,
            self.provider,
        ))
    }
    pub(crate) fn new(
        publication: super::Publication,
        caller: Context,
        generation: Option<Weak<Generation>>,
    ) -> Result<Self, ServiceLookupError> {
        Ok(Self {
            value: publication.value::<S>()?,
            provider: publication.owner,
            publication,
            caller,
            generation,
        })
    }
    pub fn caller(&self) -> &Context {
        &self.caller
    }
    pub fn provider(&self) -> Option<FiberId> {
        self.provider
    }
    /// Track nested service objects through a caller while retaining the exact
    /// publication's invocation guard. The definition site is explicit metadata.
    pub fn trace(&self, definition: Context) -> super::Traceable<S> {
        super::Traceable::service(
            self.value.clone(),
            self.publication.clone(),
            self.caller.clone(),
            definition,
            self.generation.clone(),
        )
    }
    pub fn extend<E: Send + Sync + 'static>(&self, extension: E) -> ExtendedServiceRef<S, E> {
        ExtendedServiceRef {
            base: self.clone(),
            extension: Arc::new(extension),
        }
    }
    fn check(&self) -> Result<(), ServiceLookupError> {
        if self.generation.as_ref().is_some_and(|generation| {
            generation
                .upgrade()
                .is_none_or(|generation| generation.is_closed())
        }) {
            return Err(ServiceLookupError::InactiveContext);
        }
        Ok(())
    }
    /// Supply the exact caller explicitly to a service method/closure.
    pub fn call<R>(
        &self,
        callback: impl FnOnce(&S, &Context) -> R,
    ) -> Result<R, ServiceLookupError> {
        self.check()?;
        let guard = self.publication.pin()?;
        Ok(guard.invoke(|| callback(&self.value, &self.caller)))
    }
    pub async fn call_async<F, Fut, R>(&self, callback: F) -> Result<R, ServiceLookupError>
    where
        F: FnOnce(super::ServiceLease<S>, Context) -> Fut,
        Fut: std::future::Future<Output = R>,
    {
        self.check()?;
        let guard = self.publication.pin()?;
        let lease = super::ServiceLease::snapshot(self.value.clone(), guard.clone(), self.provider);
        Ok(guard
            .invoke_async(async { callback(lease, self.caller.clone()).await })
            .await)
    }
}
impl<S: InvocableService> ServiceRef<S> {
    pub async fn invoke(&self, args: S::Args) -> Result<S::Output, ServiceLookupError> {
        self.check()?;
        let guard = self.publication.pin()?;
        Ok(guard
            .invoke_async(async { self.value.invoke(self.caller.clone(), args).await })
            .await)
    }
}

pub struct ExtendedServiceRef<S: Service, E> {
    base: ServiceRef<S>,
    extension: Arc<E>,
}
impl<S: Service, E> Clone for ExtendedServiceRef<S, E> {
    fn clone(&self) -> Self {
        Self {
            base: self.base.clone(),
            extension: self.extension.clone(),
        }
    }
}
impl<S: Service, E> ExtendedServiceRef<S, E> {
    pub fn base(&self) -> &ServiceRef<S> {
        &self.base
    }
    pub fn extension(&self) -> &E {
        &self.extension
    }
    pub fn call<R>(
        &self,
        callback: impl FnOnce(&S, &E, &Context) -> R,
    ) -> Result<R, ServiceLookupError> {
        self.base
            .call(|value, caller| callback(value, &self.extension, caller))
    }
}
impl<S: InvocableService, E: ServiceExtension<S>> ExtendedServiceRef<S, E> {
    pub async fn invoke(&self, args: S::Args) -> Result<S::Output, ServiceLookupError> {
        self.base.check()?;
        let guard = self.base.publication.pin()?;
        Ok(guard
            .invoke_async(async {
                self.extension
                    .invoke(&self.base.value, self.base.caller.clone(), args)
                    .await
            })
            .await)
    }
}
impl<S: InterceptedService> ServiceRef<S> {
    pub fn resolve_config(
        &self,
        base: S::Config,
        head: impl IntoIterator<Item = S::Intercept>,
    ) -> Result<S::Config, ServiceCallError> {
        self.check()?;
        Ok(self.caller.resolve_intercept::<S>(base, head)?)
    }
}

impl Context {
    pub fn get<S: Service>(&self) -> Result<ServiceRef<S>, ServiceLookupError> {
        super::control::get::<S>(self)
    }
    pub fn with_service_intercept<S: InterceptedService>(&self, value: S::Intercept) -> Self {
        self.with_intercept::<S>(value)
    }
    pub fn resolve_intercept<S: InterceptedService>(
        &self,
        mut base: S::Config,
        head: impl IntoIterator<Item = S::Intercept>,
    ) -> Result<S::Config, InterceptError> {
        for layer in self.service_view.checked_intercepts::<S, S::Intercept>()? {
            S::merge(&mut base, &layer);
        }
        for layer in head {
            S::merge(&mut base, &layer);
        }
        Ok(base)
    }
}

impl crate::PluginRunContext {
    pub fn with_service_intercept<S: InterceptedService>(&self, value: S::Intercept) -> Self {
        self.with_intercept::<S>(value)
    }
}
