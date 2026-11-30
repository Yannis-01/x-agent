//! One effect runner for returned disposers and sync/async sequences.
use super::{AcquireError, IntoEffect};
use crate::{CallbackError, ResourceGroup};
use futures_util::{FutureExt, Stream, StreamExt, future::BoxFuture};
use std::{
    error::Error,
    future::Future,
    pin::Pin,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

type Cleanup =
    Box<dyn FnOnce() -> BoxFuture<'static, Result<(), Box<dyn Error + Send + Sync>>> + Send>;
type Item = Result<Cleanup, CallbackError>;

/// Rust's explicit representation of TS's iterable/async iterable effect body.
/// A plain cleanup closure also implements IntoEffect and needs no wrapper.
pub struct Effect(Body);
enum Body {
    Iter(Box<dyn Iterator<Item = Item> + Send>),
    Stream(Pin<Box<dyn Stream<Item = Item> + Send>>),
}
fn cleanup<D, F, E>(dispose: D) -> Cleanup
where
    D: FnOnce() -> F + Send + 'static,
    F: Future<Output = Result<(), E>> + Send + 'static,
    E: Into<Box<dyn Error + Send + Sync>> + 'static,
{
    Box::new(move || Box::pin(async move { dispose().await.map_err(Into::into) }))
}
impl Effect {
    pub fn empty() -> Self {
        Self::iter(std::iter::empty::<
            fn() -> std::future::Ready<Result<(), std::convert::Infallible>>,
        >())
    }
    pub fn iter<I, D, F, E>(items: I) -> Self
    where
        I: IntoIterator<Item = D>,
        I::IntoIter: Send + 'static,
        D: FnOnce() -> F + Send + 'static,
        F: Future<Output = Result<(), E>> + Send + 'static,
        E: Into<Box<dyn Error + Send + Sync>> + 'static,
    {
        Self(Body::Iter(Box::new(
            items.into_iter().map(|d| Ok(cleanup(d))),
        )))
    }
    pub fn try_iter<I, D, F, E, S>(items: I) -> Self
    where
        I: IntoIterator<Item = Result<D, S>>,
        I::IntoIter: Send + 'static,
        D: FnOnce() -> F + Send + 'static,
        F: Future<Output = Result<(), E>> + Send + 'static,
        E: Into<Box<dyn Error + Send + Sync>> + 'static,
        S: Error + Send + Sync + 'static,
    {
        Self(Body::Iter(Box::new(items.into_iter().map(|d| {
            d.map(cleanup).map_err(CallbackError::with_source)
        }))))
    }
    pub fn stream<S, D, F, E>(items: S) -> Self
    where
        S: Stream<Item = D> + Send + 'static,
        D: FnOnce() -> F + Send + 'static,
        F: Future<Output = Result<(), E>> + Send + 'static,
        E: Into<Box<dyn Error + Send + Sync>> + 'static,
    {
        Self(Body::Stream(Box::pin(items.map(|d| Ok(cleanup(d))))))
    }
    pub fn try_stream<S, D, F, E, X>(items: S) -> Self
    where
        S: Stream<Item = Result<D, X>> + Send + 'static,
        D: FnOnce() -> F + Send + 'static,
        F: Future<Output = Result<(), E>> + Send + 'static,
        E: Into<Box<dyn Error + Send + Sync>> + 'static,
        X: Error + Send + Sync + 'static,
    {
        Self(Body::Stream(Box::pin(items.map(|d| {
            d.map(cleanup).map_err(CallbackError::with_source)
        }))))
    }
    async fn collect(
        self,
        target: &mut Vec<Cleanup>,
        stopping: &AtomicBool,
        cancelled: &crate::GenerationCancellation,
    ) -> Result<(), CallbackError> {
        match self.0 {
            Body::Iter(items) => {
                for item in items {
                    target.push(item?);
                }
            }
            Body::Stream(mut items) => {
                // TS async iterators begin after a Promise reaction, and stop
                // between next() calls. An already-started next is not aborted.
                super::yield_now().await;
                while !stopping.load(Ordering::Acquire) && !cancelled.is_cancelled() {
                    match items.next().await {
                        Some(item) => target.push(item?),
                        None => break,
                    }
                }
            }
        }
        Ok(())
    }
}
impl IntoEffect for Effect {
    fn into_effect(self) -> Effect {
        self
    }
}
impl<D, F, E> IntoEffect for D
where
    D: FnOnce() -> F + Send + 'static,
    F: Future<Output = Result<(), E>> + Send + 'static,
    E: Into<Box<dyn Error + Send + Sync>> + 'static,
{
    fn into_effect(self) -> Effect {
        Effect::iter(std::iter::once(self))
    }
}

pub(crate) struct Runner {
    send: Option<tokio::sync::oneshot::Sender<Vec<Cleanup>>>,
    items: Vec<Cleanup>,
    stopping: Arc<AtomicBool>,
}
impl Drop for Runner {
    fn drop(&mut self) {
        if let Some(send) = self.send.take() {
            let _ = send.send(std::mem::take(&mut self.items));
        }
    }
}
impl Runner {
    pub(crate) fn prepare(group: &ResourceGroup) -> Result<Self, crate::GenerationClosed> {
        let (send, receive) = tokio::sync::oneshot::channel::<Vec<Cleanup>>();
        let stopping = Arc::new(AtomicBool::new(false));
        let stop = stopping.clone();
        group.defer("setup", move || async move {
            stop.store(true, Ordering::Release);
            let mut first = None;
            for dispose in receive.await.unwrap_or_default().into_iter().rev() {
                match std::panic::AssertUnwindSafe(async { dispose().await })
                    .catch_unwind()
                    .await
                {
                    Ok(Ok(())) => {}
                    Ok(Err(error)) => {
                        first.get_or_insert(error);
                    }
                    Err(payload) => {
                        crate::panic_boundary::discard(payload);
                        first.get_or_insert_with(|| {
                            Box::new(CallbackError::new("effect cleanup panicked"))
                        });
                    }
                }
            }
            match first {
                Some(error) => Err(error),
                None => Ok(()),
            }
        })?;
        Ok(Self {
            send: Some(send),
            items: Vec::new(),
            stopping,
        })
    }
    pub(crate) fn start<F, D, E>(
        mut self,
        group: &mut ResourceGroup,
        queue: &crate::microtask::Microtasks,
        setup: F,
    ) -> BoxFuture<'static, Result<(), AcquireError<E>>>
    where
        F: Future<Output = Result<D, E>> + Send + 'static,
        D: IntoEffect,
        E: Error + Send + Sync + 'static,
    {
        let (ready, wait) = tokio::sync::oneshot::channel();
        group.set_initialization(
            async move {
                wait.await
                    .unwrap_or_else(|_| Err(Arc::new(CallbackError::new("effect runner stopped"))))
            }
            .boxed()
            .shared(),
        );
        let retiring = group.clone();
        let cancelled = group.cancellation();
        let call = crate::execution::start(queue, async move {
            let outcome = std::panic::AssertUnwindSafe(async {
                let body = setup.await.map_err(AcquireError::Setup)?.into_effect();
                body.collect(&mut self.items, &self.stopping, &cancelled)
                    .await
                    .map_err(|error| AcquireError::Body(Arc::new(error)))
            })
            .catch_unwind()
            .await
            .unwrap_or_else(|payload| {
                crate::panic_boundary::discard(payload);
                Err(AcquireError::Panicked)
            });
            // Deliver the collected disposers before a rollback joins teardown.
            drop(self);
            let notification = outcome.as_ref().map(|_| ()).map_err(|error| match error {
                AcquireError::Body(error) => error.clone(),
                error => Arc::new(CallbackError::new(error.to_string())),
            });
            let _ = ready.send(notification);
            if outcome.is_err() {
                retiring.request_close();
            }
            outcome
        });
        async move {
            call.await
                .map_err(|_| AcquireError::Closed(crate::GenerationClosed))?
        }
        .boxed()
    }
}
