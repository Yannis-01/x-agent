//! Registration checks can change the callback/options before anything is stored.
use super::{CallbackError, Event, Listener, ListenerKind, ListenerOptions};
use crate::{Context, EventRouting};
use std::sync::Arc;

mod any;
pub(crate) use any::{AnyDispatchEvent, AnyDispatchPolicy, AnyListenerEvent, AnyListenerPolicy};
pub use any::{
    AnyDispatchRequest, AnyListenerRegistration, DispatchArgumentError, ListenerReplacementError,
};

pub struct ListenerRegistration<E: Event> {
    seal: Arc<()>,
    context: Context,
    listener: Listener<E>,
    options: ListenerOptions,
}
impl<E: Event> ListenerRegistration<E> {
    pub(crate) fn new(context: Context, listener: Listener<E>, options: ListenerOptions) -> Self {
        Self {
            seal: Arc::new(()),
            context,
            listener,
            options,
        }
    }
    pub fn context(&self) -> &Context {
        &self.context
    }
    pub(crate) fn seal(&self) -> Arc<()> {
        self.seal.clone()
    }
    pub fn listener(&self) -> &Listener<E> {
        &self.listener
    }
    pub fn kind(&self) -> ListenerKind {
        self.listener.kind()
    }
    pub fn options(&self) -> ListenerOptions {
        self.options
    }
    pub fn with_listener(mut self, listener: Listener<E>) -> Self {
        self.listener = listener;
        self
    }
    pub fn with_options(mut self, options: ListenerOptions) -> Self {
        self.options = options;
        self
    }
    pub(crate) fn into_parts(self) -> (Listener<E>, ListenerOptions) {
        (self.listener, self.options)
    }
}

#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum ListenerRegistrationError {
    #[error("listener check returned a different registration request")]
    WrongRequest,
    #[error("listener registration was rejected")]
    Rejected(#[source] CallbackError),
    #[error("listener registration check panicked")]
    Panicked,
    #[error("listener registration check recursively invoked itself")]
    Recursive,
}

type Check<E> =
    dyn Fn(ListenerRegistration<E>) -> Result<ListenerRegistration<E>, CallbackError> + Send + Sync;
pub(crate) struct ListenerPolicy<E: Event>(Arc<Check<E>>);
impl<E: Event> Clone for ListenerPolicy<E> {
    fn clone(&self) -> Self {
        Self(self.0.clone())
    }
}
impl<E: Event> ListenerPolicy<E> {
    pub(crate) fn new(
        check: impl Fn(ListenerRegistration<E>) -> Result<ListenerRegistration<E>, CallbackError>
        + Send
        + Sync
        + 'static,
    ) -> Self {
        Self(Arc::new(check))
    }
    pub(crate) fn run(
        &self,
        registration: ListenerRegistration<E>,
    ) -> Result<ListenerRegistration<E>, CallbackError> {
        (self.0)(registration)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum DispatchMode {
    Emit,
    Parallel,
    Serial,
    Bail,
    NotifySerial,
    Waterfall,
}

// Temporary source compatibility for adapters awaiting migration. The canonical
// public vocabulary remains Emit/Parallel/Serial/Bail/Waterfall.
#[allow(non_upper_case_globals)]
impl DispatchMode {
    #[doc(hidden)]
    pub const EmitNow: Self = Self::Emit;
    #[doc(hidden)]
    pub const EmitParallel: Self = Self::Parallel;
    #[doc(hidden)]
    pub const Query: Self = Self::Serial;
    #[doc(hidden)]
    pub const QuerySync: Self = Self::Bail;
}

/// A check can replace arguments, but cannot change caller identity or routing.
pub struct DispatchRequest<E: Event> {
    seal: Arc<()>,
    context: Context,
    routing: EventRouting,
    mode: DispatchMode,
    args: E::Args,
}
impl<E: Event> DispatchRequest<E> {
    pub(crate) fn new(
        context: Context,
        routing: EventRouting,
        mode: DispatchMode,
        args: E::Args,
    ) -> Self {
        Self {
            seal: Arc::new(()),
            context,
            routing,
            mode,
            args,
        }
    }
    pub fn context(&self) -> &Context {
        &self.context
    }
    pub(crate) fn seal(&self) -> Arc<()> {
        self.seal.clone()
    }
    pub fn routing(&self) -> &EventRouting {
        &self.routing
    }
    pub fn mode(&self) -> DispatchMode {
        self.mode
    }
    pub fn args(&self) -> &E::Args {
        &self.args
    }
    pub fn with_args(mut self, args: E::Args) -> Self {
        self.args = args;
        self
    }
    pub(crate) fn into_args(self) -> E::Args {
        self.args
    }
}

#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum DispatchCheckError {
    #[error("dispatch check returned a different request")]
    WrongRequest,
    #[error("event dispatch was rejected")]
    Rejected(#[source] CallbackError),
    #[error("event dispatch check panicked")]
    Panicked,
    #[error("event dispatch check recursively invoked itself")]
    Recursive,
}

type DispatchCheck<E> =
    dyn Fn(DispatchRequest<E>) -> Result<DispatchRequest<E>, CallbackError> + Send + Sync;
pub(crate) struct DispatchPolicy<E: Event>(Arc<DispatchCheck<E>>);
impl<E: Event> Clone for DispatchPolicy<E> {
    fn clone(&self) -> Self {
        Self(self.0.clone())
    }
}
impl<E: Event> DispatchPolicy<E> {
    pub(crate) fn new(
        check: impl Fn(DispatchRequest<E>) -> Result<DispatchRequest<E>, CallbackError>
        + Send
        + Sync
        + 'static,
    ) -> Self {
        Self(Arc::new(check))
    }
    pub(crate) fn run(
        &self,
        request: DispatchRequest<E>,
    ) -> Result<DispatchRequest<E>, CallbackError> {
        (self.0)(request)
    }
}

pub(crate) struct DispatchChecks<E: Event> {
    pub(crate) context: Arc<Context>,
    routing: EventRouting,
    policies: Vec<Arc<super::store::RawListener>>,
    event: std::marker::PhantomData<fn() -> E>,
}
impl<E: Event> Clone for DispatchChecks<E> {
    fn clone(&self) -> Self {
        Self {
            context: self.context.clone(),
            routing: self.routing.clone(),
            policies: self.policies.clone(),
            event: std::marker::PhantomData,
        }
    }
}
impl<E: Event> DispatchChecks<E> {
    pub(crate) fn new(
        context: Context,
        routing: EventRouting,
        policies: Vec<Arc<super::store::RawListener>>,
    ) -> Self {
        Self {
            context: Arc::new(context),
            routing,
            policies,
            event: std::marker::PhantomData,
        }
    }
    pub(crate) fn run(
        &self,
        mode: DispatchMode,
        args: E::Args,
    ) -> Result<E::Args, super::DispatchError> {
        if self.policies.is_empty() {
            return Ok(args);
        }
        let mut request =
            DispatchRequest::<E>::new((*self.context).clone(), self.routing.clone(), mode, args);
        for policy in &self.policies {
            let checked = if policy.kind == ListenerKind::AnyDispatchPolicy {
                policy
                    .check_any_dispatch(AnyDispatchRequest::from_typed(request))
                    .and_then(AnyDispatchRequest::into_typed::<E>)
            } else {
                policy.check_dispatch(request)
            };
            request = checked.map_err(|reason| super::DispatchError::Check {
                registration: policy.sequence(),
                reason,
            })?;
        }
        Ok(request.into_args())
    }
    pub(crate) fn clear(&mut self) {
        self.policies.clear();
    }
}
