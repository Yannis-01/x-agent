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
    seal: Arc<()>,
    context: Context,
    name: &'static str,
    event_type: TypeId,
    event_type_name: &'static str,
    listener: Box<dyn Any + Send + Sync>,
    kind: ListenerKind,
    options: ListenerOptions,
}
impl AnyListenerRegistration {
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
        Self {
            seal: request.seal,
            context: request.context,
            name: E::NAME,
            event_type: TypeId::of::<E>(),
            event_type_name: type_name::<E>(),
            kind: request.listener.kind(),
            listener: Box::new(request.listener),
            options: request.options,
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
            listener: *listener,
            options: self.options,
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
type RegistrationCheck =
    dyn Fn(AnyListenerRegistration) -> Result<AnyListenerRegistration, CallbackError> + Send + Sync;
#[derive(Clone)]
pub(crate) struct AnyListenerPolicy(Arc<RegistrationCheck>);
impl AnyListenerPolicy {
    pub(crate) fn new(
        check: impl Fn(AnyListenerRegistration) -> Result<AnyListenerRegistration, CallbackError>
        + Send
        + Sync
        + 'static,
    ) -> Self {
        Self(Arc::new(check))
    }
    pub(crate) fn run(
        &self,
        request: AnyListenerRegistration,
    ) -> Result<AnyListenerRegistration, CallbackError> {
        (self.0)(request)
    }
}
pub(crate) struct AnyListenerEvent;
impl Event for AnyListenerEvent {
    const NAME: &'static str = "<all listener registrations>";
    type Args = ();
    type Output = ();
}

type Check = dyn Fn(AnyDispatchRequest) -> Result<AnyDispatchRequest, CallbackError> + Send + Sync;
#[derive(Clone)]
pub(crate) struct AnyDispatchPolicy(Arc<Check>);
impl AnyDispatchPolicy {
    pub(crate) fn new(
        check: impl Fn(AnyDispatchRequest) -> Result<AnyDispatchRequest, CallbackError>
        + Send
        + Sync
        + 'static,
    ) -> Self {
        Self(Arc::new(check))
    }
    pub(crate) fn run(
        &self,
        request: AnyDispatchRequest,
    ) -> Result<AnyDispatchRequest, CallbackError> {
        (self.0)(request)
    }
}
pub(crate) struct AnyDispatchEvent;
impl Event for AnyDispatchEvent {
    const NAME: &'static str = "<all event dispatches>";
    type Args = ();
    type Output = ();
}
