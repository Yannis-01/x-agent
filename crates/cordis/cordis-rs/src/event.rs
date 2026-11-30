//! 类型化事件、监听角色和路由契约。

use crate::effect::GenerationCancellation;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use thiserror::Error;

mod bail;
mod dispatch;
mod interceptor;
mod internal;
mod policy;
mod result;
pub use interceptor::{ListenerCall, ListenerResult};
mod snapshot;
pub(crate) type SyncInvocation<E> = Box<
    dyn FnOnce(<E as Event>::Args) -> Result<Option<<E as Event>::Output>, DispatchError> + Send,
>;
mod store;

pub use bail::{Bail, BailValue};
pub use dispatch::EventDispatch;
pub use internal::{
    InternalPlugin, InternalService, InternalStatus, PluginChange, PluginChangeKind, ServiceChange,
    StatusChange,
};
pub(crate) use policy::DispatchChecks;
pub use policy::{
    AnyDispatchRequest, AnyListenerRegistration, DispatchArgumentError, DispatchCheckError,
    DispatchMode, DispatchRequest, ListenerRegistration, ListenerRegistrationError,
    ListenerReplacementError,
};
pub(crate) use policy::{ListenerPolicy, Policy, PolicyRequest};
pub use result::BailResult;
pub use snapshot::Dispatch;
pub(crate) use store::{EventStore, ListenerOccurrence, RetiredListener, StagedListener};

pub trait Event: Send + Sync + 'static {
    const NAME: &'static str;
    type Args: Clone + Send + Sync + 'static;
    type Output: Send + Sync + 'static;
}

/// A runtime-owned event namespace, independent of ancestor routing scopes.
/// A protocol bridge can allocate one per runtime-defined event name without
/// leaking strings or letting an unrelated event consume a once listener.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct EventNamespace {
    pub(crate) runtime_id: u64,
    pub(crate) identity: u64,
}

/// EventScope 只参与事件路由。相同父级派生出的两个 EventScope 是不同位置。
#[derive(Clone)]
pub struct EventScope(Arc<ScopeNode>);

struct ScopeNode {
    provenance: Arc<()>,
    parent: Option<EventScope>,
}

impl EventScope {
    fn root() -> Self {
        Self(Arc::new(ScopeNode {
            provenance: Arc::new(()),
            parent: None,
        }))
    }

    fn child(&self) -> Self {
        Self(Arc::new(ScopeNode {
            provenance: self.0.provenance.clone(),
            parent: Some(self.clone()),
        }))
    }

    fn same_runtime(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0.provenance, &other.0.provenance)
    }

    fn contains(&self, candidate: &Self) -> bool {
        let mut scope = Some(candidate);
        while let Some(current) = scope {
            if self == current {
                return true;
            }
            scope = current.0.parent.as_ref();
        }
        false
    }
}

impl PartialEq for EventScope {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl Eq for EventScope {}

impl std::fmt::Debug for EventScope {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EventScope").finish_non_exhaustive()
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum EventRouting {
    /// Dispatch without a target filter, including scoped listeners.
    Broadcast,
    GlobalOnly,
    /// Notify scoped listeners at the target and its ancestors, plus global listeners.
    TargetAndAncestors(EventScope),
    /// Notify scoped listeners at the target and its descendants, plus global listeners.
    Subtree(EventScope),
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct ListenerOptions {
    global: bool,
    priority: i32,
    once: bool,
    prepend: bool,
}

/// Immutable registration metadata; inspecting it never claims a callback.
#[derive(Clone, Debug)]
pub struct ListenerInfo {
    event_name: &'static str,
    registration: u64,
    owner: Option<crate::FiberId>,
    scope: Option<EventScope>,
    kind: ListenerKind,
    options: ListenerOptions,
    context: Option<crate::context::WeakContext>,
}
impl ListenerInfo {
    pub fn event_name(&self) -> &'static str {
        self.event_name
    }
    /// The exact derived view used to register this listener. Returns None once
    /// that view's runtime or plugin access has been released. This metadata
    /// does not keep a plugin alive or acquire permission to invoke it.
    pub fn context(&self) -> Option<crate::Context> {
        self.context.as_ref()?.upgrade()
    }
    pub fn registration(&self) -> u64 {
        self.registration
    }
    pub fn owner(&self) -> Option<crate::FiberId> {
        self.owner
    }
    pub fn event_scope(&self) -> Option<&EventScope> {
        self.scope.as_ref()
    }
    pub fn kind(&self) -> ListenerKind {
        self.kind
    }
    pub fn priority(&self) -> i32 {
        self.options.priority
    }
    pub fn is_once(&self) -> bool {
        self.options.once
    }
    pub fn is_prepend(&self) -> bool {
        self.options.prepend
    }
}

#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum SelectionError {
    #[error("event selection predicate panicked")]
    PredicatePanicked,
}

impl ListenerOptions {
    pub fn is_once(&self) -> bool {
        self.once
    }
    pub fn is_global(&self) -> bool {
        self.global
    }
    pub fn is_prepend(&self) -> bool {
        self.prepend
    }
    pub fn priority_value(&self) -> i32 {
        self.priority
    }
    pub fn scoped() -> Self {
        Self::default()
    }

    pub fn global() -> Self {
        Self {
            global: true,
            ..Self::default()
        }
    }

    pub fn priority(mut self, priority: i32) -> Self {
        self.priority = priority;
        self
    }

    pub fn once(mut self) -> Self {
        self.once = true;
        self
    }

    /// Insert before previous listeners of the same integer priority.
    pub fn prepend(mut self) -> Self {
        self.prepend = true;
        self
    }
}

#[derive(Debug, Error)]
#[error("{0}")]
pub struct CallbackError(#[source] Box<dyn std::error::Error + Send + Sync>);

impl CallbackError {
    pub(crate) fn into_box(self) -> Box<dyn std::error::Error + Send + Sync> {
        self.0
    }
    pub(crate) fn from_box(error: Box<dyn std::error::Error + Send + Sync>) -> Self {
        Self(error)
    }
    pub fn new(message: impl Into<String>) -> Self {
        Self(Box::new(std::io::Error::other(message.into())))
    }

    pub fn with_source(error: impl std::error::Error + Send + Sync + 'static) -> Self {
        Self(Box::new(error))
    }
}

#[derive(Debug)]
pub struct CallbackFailure {
    pub registration: u64,
    pub error: CallbackError,
}

#[derive(Debug, Error)]
pub enum DispatchError {
    #[error("snapshot prepared for {prepared:?}, invoked as {requested:?}")]
    WrongMode {
        prepared: DispatchMode,
        requested: DispatchMode,
    },
    #[error("listener {registration} ({kind:?}) cannot be invoked in {mode:?} mode")]
    UnsupportedListener {
        registration: u64,
        kind: ListenerKind,
        mode: DispatchMode,
    },
    #[error("event dispatch check failed at registration {registration}")]
    Check {
        registration: u64,
        #[source]
        reason: DispatchCheckError,
    },
    #[error("invalid event name")]
    InvalidEventName,
    #[error("scope belongs to another runtime")]
    ForeignRuntime,
    #[error("event {0} is already registered with another type")]
    EventTypeConflict(&'static str),
    #[error("event listener registration sequence exhausted")]
    SequenceExhausted,
    #[error("event callbacks failed")]
    Callbacks(Vec<CallbackFailure>),
    #[error("waterfall terminal failed: {0}")]
    Terminal(#[source] CallbackError),
}

type EventFuture<T> = Pin<Box<dyn Future<Output = Result<T, CallbackError>> + Send + 'static>>;
pub type ScopedEventFuture<'a, T> =
    Pin<Box<dyn Future<Output = Result<T, CallbackError>> + Send + 'a>>;
type Handler<E, T> =
    dyn Fn(ListenerContext, <E as Event>::Args) -> EventFuture<T> + Send + Sync + 'static;
type SyncHandler<E, T> =
    dyn Fn(ListenerContext, <E as Event>::Args) -> Result<T, CallbackError> + Send + Sync + 'static;
type AroundHandler<E> = dyn Fn(ListenerContext, <E as Event>::Args, EventNext<E>) -> EventFuture<<E as Event>::Output>
    + Send
    + Sync
    + 'static;

// Callback/observer/responder are authoring shapes, not execution strategies.
// Normalize their optional value here and retain their public classification
// on Listener for routing eligibility and registration diagnostics.
enum Role<E: Event> {
    Async(Box<Handler<E, Option<E::Output>>>),
    Sync(Box<SyncHandler<E, Option<E::Output>>>),
    Mapper(Box<Handler<E, E::Args>>),
    Around(Box<AroundHandler<E>>),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum ListenerKind {
    Callback,
    SyncCallback,
    AnyListenerPolicy,
    AnyDispatchPolicy,
    DispatchPolicy,
    Observer,
    SyncObserver,
    Responder,
    SyncResponder,
    Mapper,
    Around,
    RegistrationPolicy,
}

pub struct Listener<E: Event>(Arc<Role<E>>, ListenerOptions, ListenerKind);

impl<E: Event> Clone for Listener<E> {
    fn clone(&self) -> Self {
        Self(self.0.clone(), self.1, self.2)
    }
}

impl<E: Event> Listener<E> {
    fn from_role(role: Role<E>, kind: ListenerKind) -> Self {
        Self(Arc::new(role), ListenerOptions::default(), kind)
    }

    /// Configure registration without adding another on/once entry point.
    pub fn options(mut self, options: ListenerOptions) -> Self {
        self.1 = options;
        self
    }

    pub(crate) fn registration_options(&self) -> ListenerOptions {
        self.1
    }

    fn kind(&self) -> ListenerKind {
        self.2
    }

    /// A normal asynchronous listener. The same callback participates in emit,
    /// parallel and serial; notification dispatch ignores its return value.
    pub fn new<F, Fut>(callback: F) -> Self
    where
        F: Fn(ListenerContext, E::Args) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<E::Output, CallbackError>> + Send + 'static,
    {
        Self::from_role(
            Role::Async(Box::new(move |ctx, args| {
                let future = callback(ctx, args);
                Box::pin(async move { future.await.map(Some) })
            })),
            ListenerKind::Callback,
        )
    }

    /// A normal synchronous listener, also usable with synchronous bail.
    pub fn sync<F>(callback: F) -> Self
    where
        F: Fn(ListenerContext, E::Args) -> Result<E::Output, CallbackError> + Send + Sync + 'static,
    {
        Self::from_role(
            Role::Sync(Box::new(move |ctx, args| callback(ctx, args).map(Some))),
            ListenerKind::SyncCallback,
        )
    }

    pub fn observer<F, Fut>(callback: F) -> Self
    where
        F: Fn(ListenerContext, E::Args) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<(), CallbackError>> + Send + 'static,
    {
        Self::from_role(
            Role::Async(Box::new(move |ctx, args| {
                let future = callback(ctx, args);
                Box::pin(async move { future.await.map(|()| None) })
            })),
            ListenerKind::Observer,
        )
    }

    pub fn observer_sync<F>(callback: F) -> Self
    where
        F: Fn(ListenerContext, E::Args) -> Result<(), CallbackError> + Send + Sync + 'static,
    {
        Self::from_role(
            Role::Sync(Box::new(move |ctx, args| {
                callback(ctx, args).map(|()| None)
            })),
            ListenerKind::SyncObserver,
        )
    }

    pub fn responder_sync<F>(callback: F) -> Self
    where
        F: Fn(ListenerContext, E::Args) -> Result<Option<E::Output>, CallbackError>
            + Send
            + Sync
            + 'static,
    {
        Self::from_role(Role::Sync(Box::new(callback)), ListenerKind::SyncResponder)
    }

    pub fn responder<F, Fut>(callback: F) -> Self
    where
        F: Fn(ListenerContext, E::Args) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<Option<E::Output>, CallbackError>> + Send + 'static,
    {
        Self::from_role(
            Role::Async(Box::new(move |ctx, args| Box::pin(callback(ctx, args)))),
            ListenerKind::Responder,
        )
    }

    pub fn mapper<F, Fut>(callback: F) -> Self
    where
        F: Fn(ListenerContext, E::Args) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<E::Args, CallbackError>> + Send + 'static,
    {
        Self::from_role(
            Role::Mapper(Box::new(move |ctx, args| Box::pin(callback(ctx, args)))),
            ListenerKind::Mapper,
        )
    }

    pub fn around<F>(callback: F) -> Self
    where
        F: Fn(ListenerContext, E::Args, EventNext<E>) -> EventFuture<E::Output>
            + Send
            + Sync
            + 'static,
    {
        Self::from_role(Role::Around(Box::new(callback)), ListenerKind::Around)
    }
}

/// An owned continuation. Calling it starts the downstream front immediately;
/// saving the handle or dropping a returned wait does not borrow the caller.
pub struct EventNext<E: Event> {
    callback: Arc<dyn Fn(E::Args) -> EventFuture<E::Output> + Send + Sync>,
    executor: crate::microtask::Microtasks,
}

impl<E: Event> Clone for EventNext<E> {
    fn clone(&self) -> Self {
        Self {
            callback: self.callback.clone(),
            executor: self.executor.clone(),
        }
    }
}

impl<E: Event> EventNext<E> {
    pub(crate) fn new(
        executor: crate::microtask::Microtasks,
        callback: impl Fn(E::Args) -> EventFuture<E::Output> + Send + Sync + 'static,
    ) -> Self {
        Self {
            callback: Arc::new(callback),
            executor,
        }
    }

    pub(crate) fn once(
        executor: crate::microtask::Microtasks,
        callback: impl FnOnce(E::Args) -> EventFuture<E::Output> + Send + 'static,
    ) -> Self {
        let callback = std::sync::Mutex::new(Some(callback));
        Self::new(executor, move |args| {
            match callback.lock().unwrap().take() {
                Some(callback) => callback(args),
                None => Box::pin(async { Err(CallbackError::new("next has already been called")) }),
            }
        })
    }

    pub fn run(
        &self,
        args: E::Args,
    ) -> impl Future<Output = Result<E::Output, CallbackError>> + Send + 'static + use<E> {
        let call = crate::execution::start(&self.executor, (self.callback)(args));
        async move {
            call.await
                .map_err(|error| CallbackError::new(format!("next operation stopped: {error}")))?
        }
    }
}

#[derive(Clone)]
pub struct ListenerContext {
    occurrence: ListenerOccurrence,
    generation: Option<GenerationCancellation>,
    caller: Option<Arc<crate::Context>>,
    registration: Option<crate::context::WeakContext>,
}

impl ListenerContext {
    /// The view which started this dispatch, including its typed extensions.
    /// Keeping it does not keep a callback claim or plugin generation alive.
    pub fn caller_context(&self) -> Option<&crate::Context> {
        self.caller.as_deref()
    }
    /// The exact view used to register the callback. It retains the original
    /// plugin's access checks even when the callback context is saved.
    pub fn registration_context(&self) -> Option<crate::Context> {
        self.registration.as_ref()?.upgrade()
    }
    pub fn is_cancelled(&self) -> bool {
        self.occurrence.is_cancelled()
            || self
                .generation
                .as_ref()
                .is_some_and(GenerationCancellation::is_cancelled)
    }

    pub async fn cancelled(&self) {
        match &self.generation {
            Some(generation) => {
                tokio::select! {
                    () = self.occurrence.cancelled() => {},
                    () = generation.cancelled() => {},
                }
            }
            None => self.occurrence.cancelled().await,
        }
    }
}

#[cfg(test)]
#[path = "../tests/unit/event/tests.rs"]
mod tests;
