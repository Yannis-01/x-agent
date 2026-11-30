//! Synchronous internal/get and internal/set middleware, using ordinary on().
use crate::{CallbackError, Context, DispatchMode, Event, Service, ServiceRef};
use std::{
    any::{Any, TypeId},
    cell::RefCell,
    sync::{Arc, Mutex},
};

#[derive(Debug, thiserror::Error)]
pub enum ServiceControlError {
    #[error(transparent)]
    Lookup(Box<super::ServiceLookupError>),
    #[error(transparent)]
    Update(Box<super::ServiceUpdateError>),
    #[error("service control continuation has expired")]
    Finished,
    #[error("recursive service control operation")]
    Recursive,
    #[error("service control returned the wrong Rust type")]
    WrongType,
    #[error("service read was intercepted without a return value")]
    NoValue,
    #[error(transparent)]
    Callback(#[from] CallbackError),
}
type Result<T> = std::result::Result<T, ServiceControlError>;
fn dispatch_error(mut error: crate::DispatchError) -> ServiceControlError {
    // A transparent next() must not change Missing/Undeclared/Closed into a
    // generic callback error merely because a middleware frame was present.
    if let crate::DispatchError::Callbacks(failures) = &mut error
        && failures.len() == 1
    {
        let failure = failures.pop().unwrap();
        match failure.error.into_box().downcast::<ServiceControlError>() {
            Ok(original) => return *original,
            Err(source) => failures.push(crate::CallbackFailure {
                registration: failure.registration,
                error: CallbackError::from_box(source),
            }),
        }
    }
    ServiceControlError::Callback(CallbackError::with_source(error))
}
impl From<ServiceControlError> for CallbackError {
    fn from(error: ServiceControlError) -> Self {
        Self::with_source(error)
    }
}
struct Continuation<T> {
    key: (u64, TypeId, bool),
    call: Box<dyn Fn() -> Result<T> + Send + Sync>,
}
pub struct ServiceNext<T>(Arc<Continuation<T>>);
impl<T> Clone for ServiceNext<T> {
    fn clone(&self) -> Self {
        Self(self.0.clone())
    }
}
impl<T> ServiceNext<T> {
    pub fn call(&self) -> Result<T> {
        let _active = if ACTIVE.with(|stack| stack.borrow().contains(&self.0.key)) {
            None
        } else {
            ACTIVE.with(|stack| stack.borrow_mut().push(self.0.key));
            Some(Active)
        };
        (self.0.call)()
    }
}
/// An opaque, lifecycle-protected service reference, not an unowned raw Arc.
#[derive(Clone)]
pub struct ServiceRead(Arc<dyn Any + Send + Sync>);
impl ServiceRead {
    pub fn new<S: Service>(value: ServiceRef<S>) -> Self {
        Self(Arc::new(value))
    }
    pub fn downcast<S: Service>(&self) -> Result<ServiceRef<S>> {
        self.0
            .downcast_ref::<ServiceRef<S>>()
            .cloned()
            .ok_or(ServiceControlError::WrongType)
    }
}
#[derive(Clone)]
pub struct ServiceGet {
    context: Context,
    name: &'static str,
    service: TypeId,
    next: Option<ServiceNext<ServiceRead>>,
}
impl ServiceGet {
    pub fn context(&self) -> &Context {
        &self.context
    }
    pub fn name(&self) -> &'static str {
        self.name
    }
    pub fn is_service<S: Service>(&self) -> bool {
        self.service == TypeId::of::<S>()
    }
    pub fn next(&self) -> Result<ServiceRead> {
        self.next
            .as_ref()
            .ok_or(ServiceControlError::Finished)?
            .call()
    }
}
type Value = Option<Arc<dyn Any + Send + Sync>>;
#[derive(Clone)]
pub struct ServiceSet {
    context: Context,
    name: &'static str,
    service: TypeId,
    value: Arc<Mutex<Value>>,
    next: Option<ServiceNext<bool>>,
}
impl ServiceSet {
    pub fn context(&self) -> &Context {
        &self.context
    }
    pub fn name(&self) -> &'static str {
        self.name
    }
    pub fn is_service<S: Service>(&self) -> bool {
        self.service == TypeId::of::<S>()
    }
    pub fn value<S: Service>(&self) -> Result<Option<Arc<S>>> {
        if !self.is_service::<S>() {
            return Err(ServiceControlError::WrongType);
        }
        self.value
            .lock()
            .unwrap()
            .clone()
            .map(|value| {
                value
                    .downcast::<S>()
                    .map_err(|_| ServiceControlError::WrongType)
            })
            .transpose()
    }
    pub fn replace<S: Service>(&self, value: Option<Arc<S>>) -> Result<()> {
        if !self.is_service::<S>() {
            return Err(ServiceControlError::WrongType);
        }
        let previous = {
            let mut current = self.value.lock().unwrap();
            std::mem::replace(
                &mut *current,
                value.map(|value| value as Arc<dyn Any + Send + Sync>),
            )
        };
        drop(previous);
        Ok(())
    }
    pub fn next(&self) -> Result<bool> {
        self.next
            .as_ref()
            .ok_or(ServiceControlError::Finished)?
            .call()
    }
}
pub struct InternalGet;
impl Event for InternalGet {
    const NAME: &'static str = "internal/get";
    type Args = ServiceGet;
    type Output = ServiceRead;
}
pub struct InternalSet;
impl Event for InternalSet {
    const NAME: &'static str = "internal/set";
    type Args = ServiceSet;
    type Output = bool;
}

trait Control: Event {
    fn with_next(args: Self::Args, next: ServiceNext<Self::Output>) -> Self::Args;
    fn finish(value: Option<Self::Output>) -> Result<Self::Output>;
}
impl Control for InternalGet {
    fn with_next(mut args: ServiceGet, next: ServiceNext<ServiceRead>) -> ServiceGet {
        args.next = Some(next);
        args
    }
    fn finish(value: Option<ServiceRead>) -> Result<ServiceRead> {
        value.ok_or(ServiceControlError::NoValue)
    }
}
impl Control for InternalSet {
    fn with_next(mut args: ServiceSet, next: ServiceNext<bool>) -> ServiceSet {
        args.next = Some(next);
        args
    }
    fn finish(value: Option<bool>) -> Result<bool> {
        Ok(value.unwrap_or(false))
    }
}
struct Chain<E: Control> {
    key: (u64, TypeId, bool),
    callbacks: Mutex<std::vec::IntoIter<crate::event::SyncInvocation<E>>>,
    args: E::Args,
    terminal: Box<dyn Fn() -> Result<E::Output> + Send + Sync>,
}
impl<E: Control> Chain<E> {
    fn proceed(self: &Arc<Self>) -> Result<E::Output> {
        let callback = self.callbacks.lock().unwrap().next();
        let Some(callback) = callback else {
            return (self.terminal)();
        };
        let chain = self.clone();
        let continuation = Arc::new(Continuation {
            key: self.key,
            call: Box::new(move || chain.proceed()),
        });
        let args = E::with_next(self.args.clone(), ServiceNext(continuation));
        let value = callback(args).map_err(dispatch_error)?;
        E::finish(value)
    }
}
thread_local! { static ACTIVE: RefCell<Vec<(u64, TypeId, bool)>> = const { RefCell::new(Vec::new()) }; }
struct Active;
impl Drop for Active {
    fn drop(&mut self) {
        ACTIVE.with(|stack| {
            stack.borrow_mut().pop();
        });
    }
}
fn run<E: Control>(
    context: &Context,
    service: TypeId,
    write: bool,
    args: E::Args,
    terminal: impl Fn() -> Result<E::Output> + Send + Sync + 'static,
) -> Result<E::Output> {
    let key = (context.inner.id, service, write);
    if ACTIVE.with(|stack| stack.borrow().contains(&key)) {
        return Err(ServiceControlError::Recursive);
    }
    ACTIVE.with(|stack| stack.borrow_mut().push(key));
    let _active = Active;
    let dispatch = context
        .dispatch::<E>(
            crate::EventRouting::Broadcast,
            args.clone(),
            DispatchMode::Bail,
        )
        .map_err(dispatch_error)?;
    Arc::new(Chain::<E> {
        key,
        callbacks: Mutex::new(dispatch.into_sync_callbacks().into_iter()),
        args,
        terminal: Box::new(terminal),
    })
    .proceed()
}
pub(crate) fn get<S: Service>(
    context: &Context,
) -> std::result::Result<ServiceRef<S>, super::ServiceLookupError> {
    if context.access.as_ref().is_some_and(|access| {
        access
            .generation()
            .upgrade()
            .is_none_or(|generation| generation.is_closed())
    }) {
        return Err(super::ServiceLookupError::InactiveContext);
    }
    let terminal = context.clone();
    let read = move || {
        ServiceRef::<S>::new(
            terminal
                .service_publication::<S>()
                .map_err(|error| ServiceControlError::Lookup(Box::new(error)))?,
            terminal.clone(),
            terminal.access.as_ref().map(|access| access.generation()),
        )
        .map(ServiceRead::new)
        .map_err(|error| ServiceControlError::Lookup(Box::new(error)))
    };
    // The TS root host reads directly; plugin reads enter internal/get.
    if context.access.is_none() {
        return ServiceRef::new(context.service_publication::<S>()?, context.clone(), None);
    }
    run::<InternalGet>(
        context,
        TypeId::of::<S>(),
        false,
        ServiceGet {
            context: context.clone(),
            name: S::NAME,
            service: TypeId::of::<S>(),
            next: None,
        },
        read,
    )
    .and_then(|value| value.downcast::<S>())
    .map(|value| value.for_caller(context.clone()))
    .map_err(|error| match error {
        ServiceControlError::Lookup(error) => *error,
        error => super::ServiceLookupError::Control(error),
    })
}
pub(crate) fn set<S: Service>(
    context: &Context,
    value: Option<Arc<S>>,
    terminal: impl Fn(Option<Arc<S>>) -> std::result::Result<(), super::ServiceUpdateError>
    + Send
    + Sync
    + 'static,
) -> std::result::Result<bool, super::ServiceUpdateError> {
    let args = ServiceSet {
        context: context.clone(),
        name: S::NAME,
        service: TypeId::of::<S>(),
        value: Arc::new(Mutex::new(
            value.map(|value| value as Arc<dyn Any + Send + Sync>),
        )),
        next: None,
    };
    let input = args.clone();
    run::<InternalSet>(context, TypeId::of::<S>(), true, args, move || {
        terminal(input.value::<S>()?)
            .map_err(|error| ServiceControlError::Update(Box::new(error)))?;
        Ok(true)
    })
    .map_err(|error| match error {
        ServiceControlError::Update(error) => *error,
        error => super::ServiceUpdateError::Control(error),
    })
}

#[cfg(test)]
#[path = "../../tests/unit/service/control.rs"]
mod tests;
