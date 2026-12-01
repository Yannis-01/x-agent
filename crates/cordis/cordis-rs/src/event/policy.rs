//! Registration checks can change the callback/options before anything is stored.
use super::{CallbackError, Event, Listener, ListenerKind, ListenerOptions};
use crate::{Context, EventRouting};
use std::sync::Arc;

mod any;
pub(crate) use any::{AnyDispatchEvent, AnyListenerEvent};
pub use any::{
    AnyDispatchRequest, AnyListenerRegistration, DispatchArgumentError, ListenerReplacementError,
};

pub struct ListenerRegistration<E: Event> {
    owner: crate::PluginRunContext,
    seal: Arc<()>,
    context: Context,
    listener: Listener<E>,
    options: ListenerOptions,
    takeover: Option<crate::EffectHandle>,
}
impl<E: Event> ListenerRegistration<E> {
    pub(crate) fn new(
        owner: crate::PluginRunContext,
        listener: Listener<E>,
        options: ListenerOptions,
    ) -> Self {
        Self {
            context: owner.context().clone(),
            owner,
            seal: Arc::new(()),
            listener,
            options,
            takeover: None,
        }
    }
    pub fn context(&self) -> &Context {
        &self.context
    }
    pub fn owner(&self) -> &crate::PluginRunContext {
        &self.owner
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
    /// Stop registration checks and return this disposer instead of registering
    /// the original listener, matching TS internal/listener's bail contract.
    pub fn takeover(mut self, disposer: crate::EffectHandle) -> Self {
        self.takeover = Some(disposer);
        self
    }
    pub fn wrap(
        mut self,
        interceptor: impl Fn(crate::ListenerCall) -> Result<crate::ListenerResult, CallbackError>
        + Send
        + Sync
        + 'static,
    ) -> Self {
        self.listener = self.listener.intercepted(Arc::new(interceptor));
        self
    }
    pub fn wrap_async<F, Fut>(mut self, interceptor: F) -> Self
    where
        F: Fn(crate::ListenerCall) -> Fut + Send + Sync + 'static,
        Fut: std::future::Future<Output = Result<crate::ListenerResult, CallbackError>>
            + Send
            + 'static,
    {
        self.listener = self.listener.intercepted_async(Arc::new(move |call| {
            Ok(crate::ListenerResult::Pending(Box::pin(interceptor(call))))
        }));
        self
    }
    pub(crate) fn take_disposer(&mut self) -> Option<crate::EffectHandle> {
        self.takeover.take()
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

// All checks use one callback representation; request types keep routing metadata
// and result validation distinct without repeating registration machinery.
type Check<R> = dyn Fn(R) -> Result<R, CallbackError> + Send + Sync;
pub(crate) struct Policy<R>(Arc<Check<R>>);
impl<R> Clone for Policy<R> {
    fn clone(&self) -> Self {
        Self(self.0.clone())
    }
}
impl<R> Policy<R> {
    pub(crate) fn new(
        check: impl Fn(R) -> Result<R, CallbackError> + Send + Sync + 'static,
    ) -> Self {
        Self(Arc::new(check))
    }
    pub(crate) fn run(&self, request: R) -> Result<R, CallbackError> {
        (self.0)(request)
    }
}
pub(crate) trait PolicyRequest: Send + Sync + 'static {
    type Event: Event;
    const KIND: ListenerKind;
}
impl<E: Event> PolicyRequest for ListenerRegistration<E> {
    type Event = E;
    const KIND: ListenerKind = ListenerKind::RegistrationPolicy;
}
impl<E: Event> PolicyRequest for DispatchRequest<E> {
    type Event = E;
    const KIND: ListenerKind = ListenerKind::DispatchPolicy;
}
impl PolicyRequest for AnyListenerRegistration {
    type Event = AnyListenerEvent;
    const KIND: ListenerKind = ListenerKind::AnyListenerPolicy;
}
impl PolicyRequest for AnyDispatchRequest {
    type Event = AnyDispatchEvent;
    const KIND: ListenerKind = ListenerKind::AnyDispatchPolicy;
}
pub(crate) type ListenerPolicy<E> = Policy<ListenerRegistration<E>>;
pub(crate) type DispatchPolicy<E> = Policy<DispatchRequest<E>>;
pub(crate) type AnyListenerPolicy = Policy<AnyListenerRegistration>;
pub(crate) type AnyDispatchPolicy = Policy<AnyDispatchRequest>;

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
