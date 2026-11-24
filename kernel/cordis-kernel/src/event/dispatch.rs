//! 快照内的回调在 Runtime 同步区间之外取得执行权并运行。

use super::store::{CallbackClaim, RawListener};
use super::{
    CallbackError, CallbackFailure, DispatchError, Event, EventFuture, EventNext, Listener,
    ListenerContext, ListenerKind, Role, ScopedEventFuture,
};
use crate::{
    lifecycle::{FiberId, in_fiber},
    panic_boundary,
};
use futures_util::future::join_all;
use std::future::{Future, poll_fn};
use std::marker::PhantomData;
use std::pin::Pin;
use std::sync::Arc;
use std::task::Poll;

pub(crate) struct DispatchEntry<E: Event> {
    pub(super) raw: Arc<RawListener>,
    event: PhantomData<fn() -> E>,
}

struct ClaimedListener<E: Event> {
    listener: Arc<Listener<E>>,
    context: ListenerContext,
    // 先释放回调，再允许注销清理捕捉到的资源。
    claim: CallbackClaim,
}

impl<E: Event> DispatchEntry<E> {
    pub(super) fn new(raw: Arc<RawListener>) -> Self {
        Self {
            raw,
            event: PhantomData,
        }
    }

    fn claim(&self, eligible: impl FnOnce(ListenerKind) -> bool) -> Option<ClaimedListener<E>> {
        if !eligible(self.raw.kind) {
            return None;
        }
        let ctx = ListenerContext {
            occurrence: self.raw.occurrence.clone(),
            generation: self.raw.generation.clone(),
        };
        if ctx.is_cancelled() {
            return None;
        }
        let claim = self.raw.occurrence.claim(self.raw.options.once)?;
        // 代次闸门和 occurrence 分开推进，防止关闭代次后才取得的 claim 进入回调。
        if ctx.is_cancelled() {
            return None;
        }
        Some(ClaimedListener {
            listener: self.raw.callback(),
            context: ctx,
            claim,
        })
    }

    fn failure(&self, error: CallbackError) -> CallbackFailure {
        CallbackFailure {
            registration: self.raw.sequence(),
            error,
        }
    }

    async fn invoke<'a, F, T>(&self, claim: &CallbackClaim, start: F) -> Result<T, CallbackError>
    where
        F: FnOnce() -> ScopedEventFuture<'a, T>,
    {
        claim.invoke(in_callback(self.raw.owner, start)).await
    }

    async fn observe(&self, args: &E::Args) -> Option<CallbackFailure> {
        let claimed = self.claim(|kind| kind == ListenerKind::Observer)?;
        let Role::Observer(callback) = claimed.listener.0.as_ref() else {
            unreachable!("listener role fixed at registration");
        };
        self.invoke(&claimed.claim, || {
            callback(claimed.context.clone(), args.clone())
        })
        .await
        .err()
        .map(|error| self.failure(error))
    }
}

pub(crate) struct EventDispatch<E: Event>(pub(super) Arc<[DispatchEntry<E>]>);

impl<E: Event> EventDispatch<E> {
    pub(crate) async fn emit(self, args: E::Args) -> Result<(), DispatchError> {
        let mut failures = Vec::new();
        for entry in self.0.iter() {
            failures.extend(entry.observe(&args).await);
        }
        report(failures)
    }

    pub(crate) async fn emit_parallel(self, args: E::Args) -> Result<(), DispatchError> {
        let failures = join_all(self.0.iter().map(|entry| entry.observe(&args))).await;
        report(failures.into_iter().flatten().collect())
    }

    pub(crate) async fn query(self, args: E::Args) -> Result<Option<E::Output>, DispatchError> {
        for entry in self.0.iter() {
            let Some(claimed) = entry.claim(|kind| kind == ListenerKind::Responder) else {
                continue;
            };
            let Role::Responder(callback) = claimed.listener.0.as_ref() else {
                unreachable!("listener role fixed at registration");
            };
            match entry
                .invoke(&claimed.claim, || {
                    callback(claimed.context.clone(), args.clone())
                })
                .await
            {
                Ok(Some(output)) => return Ok(Some(output)),
                Ok(None) => continue,
                Err(error) => return Err(DispatchError::Callbacks(vec![entry.failure(error)])),
            }
        }
        Ok(None)
    }

    pub(crate) async fn waterfall<F, Fut>(
        self,
        args: E::Args,
        terminal: F,
    ) -> Result<E::Output, DispatchError>
    where
        F: FnOnce(E::Args) -> Fut + Send + 'static,
        Fut: Future<Output = Result<E::Output, CallbackError>> + Send + 'static,
    {
        waterfall_step(
            self.0,
            0,
            args,
            Box::new(move |arg| Box::pin(terminal(arg))),
        )
        .await
    }
}

type Terminal<E> =
    Box<dyn FnOnce(<E as Event>::Args) -> EventFuture<<E as Event>::Output> + Send + 'static>;
type WaterfallFuture<E> =
    Pin<Box<dyn Future<Output = Result<<E as Event>::Output, DispatchError>> + Send + 'static>>;

fn waterfall_step<E: Event>(
    entries: Arc<[DispatchEntry<E>]>,
    mut cursor: usize,
    mut args: E::Args,
    terminal: Terminal<E>,
) -> WaterfallFuture<E> {
    Box::pin(async move {
        while let Some(entry) = entries.get(cursor) {
            cursor += 1;
            let Some(claimed) =
                entry.claim(|kind| matches!(kind, ListenerKind::Mapper | ListenerKind::Around))
            else {
                continue;
            };
            match claimed.listener.0.as_ref() {
                Role::Mapper(callback) => {
                    args = entry
                        .invoke(&claimed.claim, || callback(claimed.context.clone(), args))
                        .await
                        .map_err(|error| DispatchError::Callbacks(vec![entry.failure(error)]))?;
                }
                Role::Around(callback) => {
                    let downstream = entries.clone();
                    let next = EventNext(Box::new(move |args| {
                        Box::pin(async move {
                            waterfall_step(downstream, cursor, args, terminal)
                                .await
                                .map_err(CallbackError::with_source)
                        })
                    }));
                    return entry
                        .invoke(&claimed.claim, || {
                            callback(claimed.context.clone(), args, next)
                        })
                        .await
                        .map_err(|error| DispatchError::Callbacks(vec![entry.failure(error)]));
                }
                Role::Observer(_) | Role::Responder(_) => {
                    unreachable!("listener role fixed at registration")
                }
            }
        }
        in_callback(None, || terminal(args))
            .await
            .map_err(DispatchError::Terminal)
    })
}

async fn in_callback<'a, F, T>(owner: Option<FiberId>, start: F) -> Result<T, CallbackError>
where
    F: FnOnce() -> ScopedEventFuture<'a, T>,
{
    if let Some(owner) = owner {
        in_fiber(owner, isolate_panic(start)).await
    } else {
        isolate_panic(start).await
    }
}

/// 构造、轮询和销毁分别隔离，避免销毁 panic 与轮询 panic 在同一次展开中叠加。
async fn isolate_panic<'a, F, T>(start: F) -> Result<T, CallbackError>
where
    F: FnOnce() -> ScopedEventFuture<'a, T>,
{
    let mut callback = CallbackFuture(Some(contain_panic(start)?));
    let result = poll_fn(|cx| {
        contain_panic(|| {
            callback
                .0
                .as_mut()
                .expect("callback pending")
                .as_mut()
                .poll(cx)
        })
        .unwrap_or_else(|error| Poll::Ready(Err(error)))
    })
    .await;
    if let Err(error) = callback.release() {
        let _ = contain_panic(|| drop(result));
        return Err(error);
    }
    result
}

struct CallbackFuture<'a, T>(Option<ScopedEventFuture<'a, T>>);

impl<T> CallbackFuture<'_, T> {
    fn release(&mut self) -> Result<(), CallbackError> {
        contain_panic(|| drop(self.0.take()))
    }
}

impl<T> Drop for CallbackFuture<'_, T> {
    fn drop(&mut self) {
        let _ = self.release();
    }
}

fn contain_panic<T>(operation: impl FnOnce() -> T) -> Result<T, CallbackError> {
    panic_boundary::run(operation).map_err(|_| CallbackError::new("event callback panicked"))
}

fn report(failures: Vec<CallbackFailure>) -> Result<(), DispatchError> {
    if failures.is_empty() {
        Ok(())
    } else {
        Err(DispatchError::Callbacks(failures))
    }
}
