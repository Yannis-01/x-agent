//! Opt-in argument type erasure for checks that cover several event types.
use super::*;
use std::any::{Any, TypeId, type_name};

/// The event and argument types stay fixed. A check must explicitly downcast
/// arguments, and cannot replace the caller, route or request identity.
pub struct AnyDispatchRequest {
    seal: Arc<()>,
    context: Context,
    routing: EventRouting,
    mode: DispatchMode,
    name: &'static str,
    event_type: TypeId,
    argument_type: &'static str,
    args: Box<dyn Any + Send + Sync>,
}
impl AnyDispatchRequest {
    pub fn event_name(&self) -> &'static str {
        self.name
    }
    pub fn is_event<E: Event>(&self) -> bool {
        self.event_type == TypeId::of::<E>()
    }
    pub fn context(&self) -> &Context {
        &self.context
    }
    pub fn routing(&self) -> &EventRouting {
        &self.routing
    }
    pub fn mode(&self) -> DispatchMode {
        self.mode
    }
    pub fn args<T: Any>(&self) -> Option<&T> {
        self.args.downcast_ref()
    }
    pub fn with_args<T: Any + Send + Sync>(
        mut self,
        args: T,
    ) -> Result<Self, DispatchArgumentError> {
        if !self.args.is::<T>() {
            return Err(DispatchArgumentError {
                expected: self.argument_type,
                received: type_name::<T>(),
            });
        }
        self.args = Box::new(args);
        Ok(self)
    }
    pub(crate) fn seal(&self) -> Arc<()> {
        self.seal.clone()
    }
    pub(super) fn from_typed<E: Event>(request: DispatchRequest<E>) -> Self {
        Self {
            seal: request.seal,
            context: request.context,
            routing: request.routing,
            mode: request.mode,
            name: E::NAME,
            event_type: TypeId::of::<E>(),
            argument_type: type_name::<E::Args>(),
            args: Box::new(request.args),
        }
    }
    pub(super) fn into_typed<E: Event>(self) -> Result<DispatchRequest<E>, DispatchCheckError> {
        if !self.is_event::<E>() {
            return Err(DispatchCheckError::WrongRequest);
        }
        let args = self
            .args
            .downcast::<E::Args>()
            .map_err(|_| DispatchCheckError::WrongRequest)?;
        Ok(DispatchRequest {
            seal: self.seal,
            context: self.context,
            routing: self.routing,
            mode: self.mode,
            args: *args,
        })
    }
}

#[derive(Debug, Clone, Copy, Eq, PartialEq, thiserror::Error)]
#[error("dispatch argument type must stay {expected}, received {received}")]
pub struct DispatchArgumentError {
    expected: &'static str,
    received: &'static str,
}
impl DispatchArgumentError {
    pub fn expected_type(&self) -> &'static str {
        self.expected
    }
    pub fn received_type(&self) -> &'static str {
        self.received
    }
}
impl From<DispatchArgumentError> for CallbackError {
    fn from(error: DispatchArgumentError) -> Self {
        Self::with_source(error)
    }
}

/// Common registration checks retain the actual event and callback types.
pub struct AnyListenerRegistration {
    owner: crate::PluginRunContext,
    wrap: fn(
        Box<dyn Any + Send + Sync>,
        crate::event::interceptor::Interceptor,
        bool,
    ) -> Box<dyn Any + Send + Sync>,
    seal: Arc<()>,
    context: Context,
    name: &'static str,
    event_type: TypeId,
    event_type_name: &'static str,
    listener: Box<dyn Any + Send + Sync>,
    kind: ListenerKind,
    options: ListenerOptions,
    takeover: Option<crate::EffectHandle>,
}
impl AnyListenerRegistration {
    pub fn owner(&self) -> &crate::PluginRunContext {
        &self.owner
    }
    pub(crate) fn event_type_id(&self) -> TypeId {
        self.event_type
    }
    pub fn wrap_async<F, Fut>(mut self, interceptor: F) -> Self
    where
        F: Fn(crate::ListenerCall) -> Fut + Send + Sync + 'static,
        Fut: std::future::Future<Output = Result<crate::ListenerResult, CallbackError>>
            + Send
            + 'static,
    {
        self.listener = (self.wrap)(
            self.listener,
            Arc::new(move |call| Ok(crate::ListenerResult::Pending(Box::pin(interceptor(call))))),
            true,
        );
        self.kind = match self.kind {
            ListenerKind::SyncCallback => ListenerKind::Callback,
            ListenerKind::SyncObserver => ListenerKind::Observer,
            ListenerKind::SyncResponder => ListenerKind::Responder,
            kind => kind,
        };
        self
    }
    /// Wrap a callback without knowing its event type. Keep sync listeners sync;
    /// use ListenerResult::Pending when wrapping an async result.
    pub fn wrap(
        mut self,
        interceptor: impl Fn(crate::ListenerCall) -> Result<crate::ListenerResult, CallbackError>
        + Send
        + Sync
        + 'static,
    ) -> Self {
        self.listener = (self.wrap)(self.listener, Arc::new(interceptor), false);
        self
    }
    pub fn event_name(&self) -> &'static str {
        self.name
    }
    pub fn is_event<E: Event>(&self) -> bool {
        self.event_type == TypeId::of::<E>()
    }
    pub fn context(&self) -> &Context {
        &self.context
    }
    pub fn kind(&self) -> ListenerKind {
        self.kind
    }
    pub fn options(&self) -> ListenerOptions {
        self.options
    }
    pub fn listener<E: Event>(&self) -> Option<&Listener<E>> {
        self.listener.downcast_ref()
    }
    pub fn with_options(mut self, options: ListenerOptions) -> Self {
        self.options = options;
        self
    }
    pub fn takeover(mut self, disposer: crate::EffectHandle) -> Self {
        self.takeover = Some(disposer);
        self
    }
    pub fn with_listener<E: Event>(
        mut self,
        listener: Listener<E>,
    ) -> Result<Self, ListenerReplacementError> {
        if !self.is_event::<E>() {
            return Err(ListenerReplacementError {
                expected: self.event_type_name,
                received: type_name::<E>(),
            });
        }
        self.kind = listener.kind();
        self.listener = Box::new(listener);
        Ok(self)
    }
    pub(crate) fn seal(&self) -> Arc<()> {
        self.seal.clone()
    }
    pub(crate) fn from_typed<E: Event>(request: ListenerRegistration<E>) -> Self {
        fn wrap<E: Event>(
            listener: Box<dyn Any + Send + Sync>,
            interceptor: crate::event::interceptor::Interceptor,
            asynchronous: bool,
        ) -> Box<dyn Any + Send + Sync> {
            let listener = listener
                .downcast::<Listener<E>>()
                .expect("registration event type");
            Box::new(if asynchronous {
                listener.intercepted_async(interceptor)
            } else {
                listener.intercepted(interceptor)
            })
        }
        Self {
            wrap: wrap::<E>,
            seal: request.seal,
            context: request.context,
            owner: request.owner,
            name: E::NAME,
            event_type: TypeId::of::<E>(),
            event_type_name: type_name::<E>(),
            kind: request.listener.kind(),
            listener: Box::new(request.listener),
            options: request.options,
            takeover: request.takeover,
        }
    }
    pub(crate) fn into_typed<E: Event>(
        self,
    ) -> Result<ListenerRegistration<E>, ListenerRegistrationError> {
        if !self.is_event::<E>() {
            return Err(ListenerRegistrationError::WrongRequest);
        }
        let listener = self
            .listener
            .downcast::<Listener<E>>()
            .map_err(|_| ListenerRegistrationError::WrongRequest)?;
        Ok(ListenerRegistration {
            seal: self.seal,
            context: self.context,
            owner: self.owner,
            listener: *listener,
            options: self.options,
            takeover: self.takeover,
        })
    }
}
#[derive(Debug, Clone, Copy, Eq, PartialEq, thiserror::Error)]
#[error("listener event type must stay {expected}, received {received}")]
pub struct ListenerReplacementError {
    expected: &'static str,
    received: &'static str,
}
impl ListenerReplacementError {
    pub fn expected_type(&self) -> &'static str {
        self.expected
    }
    pub fn received_type(&self) -> &'static str {
        self.received
    }
}
impl From<ListenerReplacementError> for CallbackError {
    fn from(error: ListenerReplacementError) -> Self {
        Self::with_source(error)
    }
}
pub(crate) struct AnyListenerEvent;
impl Event for AnyListenerEvent {
    const NAME: &'static str = "<all listener registrations>";
    type Args = ();
    type Output = ();
}

pub(crate) struct AnyDispatchEvent;
impl Event for AnyDispatchEvent {
    const NAME: &'static str = "<all event dispatches>";
    type Args = ();
    type Output = ();
}
