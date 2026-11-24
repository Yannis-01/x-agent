//! 类型化事件、监听角色和路由契约。

use crate::effect::GenerationCancellation;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use thiserror::Error;

mod dispatch;
mod store;

pub(crate) use dispatch::EventDispatch;
pub(crate) use store::{
    EventStore, ListenerOccurrence, RetiredListener, StagedListener, invoking_callback,
};

pub trait Event: Send + Sync + 'static {
    const NAME: &'static str;
    type Args: Clone + Send + Sync + 'static;
    type Output: Send + Sync + 'static;
}

/// Scope 只参与事件路由。相同父级派生出的两个 Scope 是不同位置。
#[derive(Clone)]
pub struct Scope(Arc<ScopeNode>);

struct ScopeNode {
    provenance: Arc<()>,
    parent: Option<Scope>,
}

impl Scope {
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

impl PartialEq for Scope {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl Eq for Scope {}

impl std::fmt::Debug for Scope {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Scope").finish_non_exhaustive()
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Routing {
    Global,
    Scoped(Scope),
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct ListenerOptions {
    global: bool,
    priority: i32,
    once: bool,
}

impl ListenerOptions {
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
}

#[derive(Debug, Error)]
#[error("{0}")]
pub struct CallbackError(#[source] Box<dyn std::error::Error + Send + Sync>);

impl CallbackError {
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
    #[error("invalid event name")]
    InvalidEventName,
    #[error("scope belongs to another runtime")]
    ForeignScope,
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
type AroundHandler<E> = dyn for<'a> Fn(
        ListenerContext,
        <E as Event>::Args,
        EventNext<'a, E>,
    ) -> ScopedEventFuture<'a, <E as Event>::Output>
    + Send
    + Sync
    + 'static;

enum Role<E: Event> {
    Observer(Box<Handler<E, ()>>),
    Responder(Box<Handler<E, Option<E::Output>>>),
    Mapper(Box<Handler<E, E::Args>>),
    Around(Box<AroundHandler<E>>),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ListenerKind {
    Observer,
    Responder,
    Mapper,
    Around,
}

pub struct Listener<E: Event>(Arc<Role<E>>);

impl<E: Event> Clone for Listener<E> {
    fn clone(&self) -> Self {
        Self(self.0.clone())
    }
}

impl<E: Event> Listener<E> {
    fn kind(&self) -> ListenerKind {
        match self.0.as_ref() {
            Role::Observer(_) => ListenerKind::Observer,
            Role::Responder(_) => ListenerKind::Responder,
            Role::Mapper(_) => ListenerKind::Mapper,
            Role::Around(_) => ListenerKind::Around,
        }
    }

    pub fn observer<F, Fut>(callback: F) -> Self
    where
        F: Fn(ListenerContext, E::Args) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<(), CallbackError>> + Send + 'static,
    {
        Self(Arc::new(Role::Observer(Box::new(move |ctx, args| {
            Box::pin(callback(ctx, args))
        }))))
    }

    pub fn responder<F, Fut>(callback: F) -> Self
    where
        F: Fn(ListenerContext, E::Args) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<Option<E::Output>, CallbackError>> + Send + 'static,
    {
        Self(Arc::new(Role::Responder(Box::new(move |ctx, args| {
            Box::pin(callback(ctx, args))
        }))))
    }

    pub fn mapper<F, Fut>(callback: F) -> Self
    where
        F: Fn(ListenerContext, E::Args) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<E::Args, CallbackError>> + Send + 'static,
    {
        Self(Arc::new(Role::Mapper(Box::new(move |ctx, args| {
            Box::pin(callback(ctx, args))
        }))))
    }

    pub fn around<F>(callback: F) -> Self
    where
        F: for<'a> Fn(
                ListenerContext,
                E::Args,
                EventNext<'a, E>,
            ) -> ScopedEventFuture<'a, E::Output>
            + Send
            + Sync
            + 'static,
    {
        Self(Arc::new(Role::Around(Box::new(callback))))
    }
}

/// Around 可以短路本次执行。continuation 只能在本次回调内消费一次。
pub struct EventNext<'a, E: Event>(Box<dyn FnOnce(E::Args) -> EventFuture<E::Output> + Send + 'a>);

impl<E: Event> EventNext<'_, E> {
    pub async fn run(self, args: E::Args) -> Result<E::Output, CallbackError> {
        (self.0)(args).await
    }
}

#[derive(Clone)]
pub struct ListenerContext {
    occurrence: ListenerOccurrence,
    generation: Option<GenerationCancellation>,
}

impl ListenerContext {
    pub fn is_cancelled(&self) -> bool {
        self.occurrence.is_closed()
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
