//! Erased callbacks retain their original sync/async execution shape.
use super::*;
use std::{
    any::Any,
    sync::atomic::{AtomicBool, Ordering},
};

pub enum ListenerResult {
    Absent,
    Ready(Box<dyn Any + Send>),
    Pending(EventFuture<ListenerResult>),
}
impl ListenerResult {
    pub fn empty() -> Self {
        Self::Absent
    }
    fn optional<T: Any + Send>(value: Option<T>) -> Self {
        value.map(Self::value).unwrap_or(Self::Absent)
    }
    pub fn value<T: Any + Send>(value: T) -> Self {
        Self::Ready(Box::new(value))
    }
    pub fn promise<T: Any + Send, F: Future<Output = Result<T, CallbackError>> + Send + 'static>(
        future: F,
    ) -> Self {
        Self::Pending(Box::pin(async move { future.await.map(Self::value) }))
    }
    pub fn into_value<T: Any + Send>(self) -> Result<T, CallbackError> {
        match self {
            Self::Absent => Err(CallbackError::new("listener returned no value")),
            Self::Ready(value) => value
                .downcast()
                .map(|v| *v)
                .map_err(|_| CallbackError::new("interceptor changed callback result type")),
            Self::Pending(_) => Err(CallbackError::new(
                "synchronous listener interceptor returned a Promise",
            )),
        }
    }
    pub async fn resolve<T: Any + Send>(self) -> Result<T, CallbackError> {
        self.await?.into_value()
    }
    fn into_optional<T: Any + Send>(self) -> Result<Option<T>, CallbackError> {
        match self {
            Self::Absent => Ok(None),
            value => value.into_value().map(Some),
        }
    }
    async fn resolve_optional<T: Any + Send>(self) -> Result<Option<T>, CallbackError> {
        self.await?.into_optional()
    }
}
#[derive(Clone)]
pub struct ListenerCall {
    node: Option<crate::wait_graph::WaitNode>,
    active: std::sync::Weak<AtomicBool>,
    context: ListenerContext,
    args: Arc<dyn Any + Send + Sync>,
    next: Arc<dyn Fn() -> Result<ListenerResult, CallbackError> + Send + Sync>,
}
impl ListenerCall {
    pub fn context(&self) -> &ListenerContext {
        &self.context
    }
    pub fn args<T: Any>(&self) -> Option<&T> {
        self.args.downcast_ref()
    }
    pub fn run(&self) -> Result<ListenerResult, CallbackError> {
        if self
            .node
            .is_some_and(|node| !crate::execution::contains_node(node))
        {
            return Err(CallbackError::new(
                "listener invocation belongs to another call chain",
            ));
        }
        if !self
            .active
            .upgrade()
            .is_some_and(|active| active.load(Ordering::Acquire))
        {
            return Err(CallbackError::new(
                "listener interceptor invocation has finished",
            ));
        }
        (self.next)()
    }
}
struct CallScope(Arc<AtomicBool>);
impl Drop for CallScope {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}
pub(crate) type Interceptor =
    Arc<dyn Fn(ListenerCall) -> Result<ListenerResult, CallbackError> + Send + Sync>;
impl<E: Event> Listener<E> {
    pub(crate) fn intercepted_async(&self, wrap: Interceptor) -> Self {
        let Role::Sync(_) = &*self.0 else {
            return self.intercepted(wrap);
        };
        let original = self.clone();
        let kind = match self.2 {
            ListenerKind::SyncObserver => ListenerKind::Observer,
            ListenerKind::SyncResponder => ListenerKind::Responder,
            _ => ListenerKind::Callback,
        };
        Self(
            Arc::new(Role::Async(Box::new(move |ctx, args| {
                let Role::Sync(callback) = &*original.0 else {
                    unreachable!()
                };
                let result = callback(ctx, args);
                Box::pin(async move { result })
            }))),
            self.1,
            kind,
        )
        .intercepted(wrap)
    }
    pub(crate) fn intercepted(&self, wrap: Interceptor) -> Self {
        let original = self.clone();
        let invoke = move |ctx: ListenerContext, args: E::Args, next: Option<EventNext<E>>| {
            let inner = original.clone();
            let c = ctx.clone();
            let a = args.clone();
            let scope = CallScope(Arc::new(AtomicBool::new(true)));
            let result = wrap(ListenerCall {
                node: crate::execution::current_node(),
                active: Arc::downgrade(&scope.0),
                context: ctx,
                args: Arc::new(args),
                next: Arc::new(move || match &*inner.0 {
                    Role::Sync(callback) => {
                        callback(c.clone(), a.clone()).map(ListenerResult::optional)
                    }
                    Role::Async(callback) => {
                        let future = callback(c.clone(), a.clone());
                        Ok(ListenerResult::Pending(Box::pin(async move {
                            future.await.map(ListenerResult::optional)
                        })))
                    }
                    Role::Mapper(callback) => {
                        Ok(ListenerResult::promise(callback(c.clone(), a.clone())))
                    }
                    Role::Around(callback) => Ok(ListenerResult::promise(callback(
                        c.clone(),
                        a.clone(),
                        next.clone().expect("middleware continuation"),
                    ))),
                }),
            });
            (scope, result)
        };
        let role = match &*self.0 {
            Role::Sync(_) => Role::Sync(Box::new(move |ctx, args| {
                let (_scope, result) = invoke(ctx, args, None);
                result?.into_optional()
            })),
            Role::Async(_) => Role::Async(Box::new(move |ctx, args| {
                let (scope, result) = invoke(ctx, args, None);
                Box::pin(async move {
                    let _scope = scope;
                    result?.resolve_optional().await
                })
            })),
            Role::Mapper(_) => Role::Mapper(Box::new(move |ctx, args| {
                let (scope, result) = invoke(ctx, args, None);
                Box::pin(async move {
                    let _scope = scope;
                    result?.resolve().await
                })
            })),
            Role::Around(_) => Role::Around(Box::new(move |ctx, args, next| {
                let (scope, result) = invoke(ctx, args, Some(next));
                Box::pin(async move {
                    let _scope = scope;
                    result?.resolve().await
                })
            })),
        };
        Self(Arc::new(role), self.1, self.2)
    }
}

impl std::future::IntoFuture for ListenerResult {
    type Output = Result<Self, CallbackError>;
    type IntoFuture = EventFuture<Self>;
    fn into_future(self) -> Self::IntoFuture {
        Box::pin(async move {
            let mut value = self;
            loop {
                match value {
                    Self::Pending(future) => value = future.await?,
                    value => return Ok(value),
                }
            }
        })
    }
}
