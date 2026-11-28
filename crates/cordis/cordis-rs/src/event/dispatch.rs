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

pub(super) struct ClaimedListener<E: Event> {
    pub(super) listener: Arc<Listener<E>>,
    pub(super) context: ListenerContext,
    // 先释放回调，再允许注销清理捕捉到的资源。
    pub(super) claim: CallbackClaim,
}

impl<E: Event> DispatchEntry<E> {
    pub(super) fn new(raw: Arc<RawListener>) -> Self {
        Self {
            raw,
            event: PhantomData,
        }
    }

    fn claim(
        &self,
        caller: Option<&Arc<crate::Context>>,
        eligible: impl FnOnce(ListenerKind) -> bool,
    ) -> Option<ClaimedListener<E>> {
        self.claim_with(caller, eligible, false)
    }

    pub(super) fn claim_with(
        &self,
        caller: Option<&Arc<crate::Context>>,
        eligible: impl FnOnce(ListenerKind) -> bool,
        pre_admitted: bool,
    ) -> Option<ClaimedListener<E>> {
        if self
            .raw
            .generation
            .as_ref()
            .is_some_and(|generation| generation.is_sealed())
        {
            return None;
        }
        if !eligible(self.raw.kind) {
            return None;
        }
        let ctx = ListenerContext {
            occurrence: self.raw.occurrence.clone(),
            generation: self.raw.generation.clone(),
            caller: caller.cloned(),
            registration: self.raw.context.clone(),
        };
        if ctx.is_cancelled()
            || self
                .raw
                .generation
                .as_ref()
                .is_some_and(|generation| generation.is_sealed())
        {
            return None;
        }
        let claim = self
            .raw
            .occurrence
            .claim(self.raw.options.once && !pre_admitted)?;
        // 代次闸门和 occurrence 分开推进，防止关闭代次后才取得的 claim 进入回调。
        if ctx.is_cancelled()
            || self
                .raw
                .generation
                .as_ref()
                .is_some_and(|generation| generation.is_sealed())
        {
            return None;
        }
        Some(ClaimedListener {
            listener: self.raw.callback(),
            context: ctx,
            claim,
        })
    }

    pub(super) fn failure(&self, error: CallbackError) -> CallbackFailure {
        CallbackFailure {
            registration: self.raw.sequence(),
            error,
        }
    }

    pub(super) async fn invoke<'a, F, T>(
        &self,
        claim: &CallbackClaim,
        start: F,
    ) -> Result<T, CallbackError>
    where
        F: FnOnce() -> ScopedEventFuture<'a, T>,
    {
        claim.invoke(in_callback(self.raw.owner, start)).await
    }

    pub(super) fn invoke_sync<T>(
        &self,
        claim: &CallbackClaim,
        callback: impl FnOnce() -> Result<T, CallbackError>,
    ) -> Result<T, CallbackError> {
        claim.invoke_sync(|| {
            let invoke = || contain_panic(callback).and_then(|result| result);
            match self.raw.owner {
                Some(owner) => crate::lifecycle::in_fiber_sync(owner, invoke),
                None => invoke(),
            }
        })
    }

    async fn observe(
        &self,
        args: &E::Args,
        caller: Option<&Arc<crate::Context>>,
    ) -> Option<CallbackFailure> {
        let claimed = self.claim(caller, |kind| {
            matches!(
                kind,
                ListenerKind::Observer
                    | ListenerKind::SyncObserver
                    | ListenerKind::Callback
                    | ListenerKind::SyncCallback
            )
        })?;
        self.observe_claimed(args, claimed).await
    }

    async fn observe_claimed(
        &self,
        args: &E::Args,
        claimed: ClaimedListener<E>,
    ) -> Option<CallbackFailure> {
        let result = match claimed.listener.0.as_ref() {
            Role::Callback(callback) => {
                self.invoke(&claimed.claim, || {
                    let future = callback(claimed.context.clone(), args.clone());
                    Box::pin(async move { future.await.map(drop) })
                })
                .await
            }
            Role::SyncCallback(callback) => self.invoke_sync(&claimed.claim, || {
                callback(claimed.context.clone(), args.clone()).map(drop)
            }),
            Role::Observer(callback) => {
                self.invoke(&claimed.claim, || {
                    callback(claimed.context.clone(), args.clone())
                })
                .await
            }
            Role::SyncObserver(callback) => self.invoke_sync(&claimed.claim, || {
                callback(claimed.context.clone(), args.clone())
            }),
            _ => unreachable!("observer role fixed at registration"),
        };
        result.err().map(|error| self.failure(error))
    }
}

/// A typed selection snapshot. Retired/consumed entries cannot acquire a new
/// invocation even if a caller retains an older snapshot.
pub struct EventDispatch<E: Event>(
    pub(super) Arc<[DispatchEntry<E>]>,
    pub(crate) Option<super::DispatchChecks<E>>,
);

impl<E: Event> Clone for EventDispatch<E> {
    fn clone(&self) -> Self {
        Self(self.0.clone(), self.1.clone())
    }
}
impl<E: Event> std::fmt::Debug for EventDispatch<E> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EventDispatch")
            .field("event", &E::NAME)
            .field("listeners", &self.0.len())
            .finish()
    }
}

impl<E: Event> EventDispatch<E> {
    fn checked(
        self,
        mode: super::DispatchMode,
        args: E::Args,
    ) -> Result<(Self, E::Args), DispatchError> {
        let args = match &self.1 {
            Some(checks) => checks.run(mode, args)?,
            None => args,
        };
        Ok((self, args))
    }
    pub(super) fn caller(&self) -> Option<&Arc<crate::Context>> {
        self.1.as_ref().map(|checks| &checks.context)
    }
    pub fn listeners(&self) -> impl ExactSizeIterator<Item = super::ListenerInfo> + '_ {
        self.0.iter().map(|entry| entry.raw.info())
    }
    /// Select an immutable snapshot outside runtime locks. Retired registrations
    /// still need a live claim at dispatch; filtering cannot resurrect them.
    pub fn filter(
        &self,
        mut predicate: impl FnMut(&super::ListenerInfo) -> bool,
    ) -> Result<Self, super::SelectionError> {
        let mut selected = Vec::new();
        for entry in self.0.iter() {
            if panic_boundary::run(|| predicate(&entry.raw.info()))
                .map_err(|_| super::SelectionError::PredicatePanicked)?
            {
                selected.push(DispatchEntry::new(entry.raw.clone()));
            }
        }
        Ok(Self(selected.into(), self.1.clone()))
    }
    pub fn len(&self) -> usize {
        self.0.len()
    }
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Invoke synchronous observers and poll each async observer once before
    /// returning. Suspended observers continue on the originating runtime.
    /// A synchronous observer error stops dispatch and is returned; async errors
    /// are delivered to `failed`. A panic in `failed` is contained.
    pub fn emit_now(
        self,
        args: E::Args,
        failed: impl Fn(CallbackFailure) + Send + Sync + 'static,
    ) -> Result<(), DispatchError> {
        self.emit_now_inner(args, Arc::new(failed), false)
    }

    /// Notify every selected observer with the same immediate execution front
    /// as `emit_now`. Report each synchronous or asynchronous failure separately
    /// and continue. Dispatch-check errors still reject the entire dispatch.
    /// The failure reporter runs outside runtime locks; its panics are contained.
    pub fn emit_now_contained(
        self,
        args: E::Args,
        failed: impl Fn(CallbackFailure) + Send + Sync + 'static,
    ) -> Result<(), DispatchError> {
        self.emit_now_inner(args, Arc::new(failed), true)
    }

    fn emit_now_inner(
        self,
        args: E::Args,
        failed: Arc<dyn Fn(CallbackFailure) + Send + Sync>,
        contained: bool,
    ) -> Result<(), DispatchError> {
        let (this, args) = self.checked(super::DispatchMode::Emit, args)?;
        let executor = this
            .caller()
            .expect("public dispatch snapshots retain their originating context")
            .inner
            .executor
            .clone();
        let report = move |error| {
            let _ = contain_panic(|| failed(error));
        };
        let failed: Arc<dyn Fn(CallbackFailure) + Send + Sync> = Arc::new(report);
        let args = Arc::new(args);
        for index in 0..this.0.len() {
            let entry = &this.0[index];
            if entry.raw.kind == ListenerKind::SyncObserver {
                let Some(claimed) = entry.claim(this.caller(), |_| true) else {
                    continue;
                };
                let Role::SyncObserver(callback) = claimed.listener.0.as_ref() else {
                    unreachable!()
                };
                let result = entry.invoke_sync(&claimed.claim, || {
                    callback(claimed.context.clone(), (*args).clone())
                });
                drop(claimed);
                if let Err(error) = result {
                    let failure = entry.failure(error);
                    if contained {
                        failed(failure);
                    } else {
                        return Err(DispatchError::Callbacks(vec![failure]));
                    }
                }
            } else if entry.raw.kind == ListenerKind::Observer {
                let entries = this.0.clone();
                let args = args.clone();
                let caller = this.caller().cloned();
                let mut future = Box::pin(crate::execution::detached(async move {
                    entries[index].observe(&args, caller.as_ref()).await
                }));
                // JS async listeners execute their prefix before returning a
                // Promise. Poll once here, then transfer the suspended future.
                let mut context =
                    std::task::Context::from_waker(futures_util::task::noop_waker_ref());
                match future.as_mut().poll(&mut context) {
                    Poll::Ready(Some(error)) => failed(error),
                    Poll::Ready(None) => {}
                    Poll::Pending => {
                        let failed = failed.clone();
                        executor.spawn(async move {
                            if let Some(error) = future.await {
                                failed(error);
                            }
                        });
                    }
                }
            }
        }
        Ok(())
    }

    pub async fn notify_serial(self, args: E::Args) -> Result<(), DispatchError> {
        let (this, args) = self.checked(super::DispatchMode::NotifySerial, args)?;
        let mut failures = Vec::new();
        for entry in this.0.iter() {
            failures.extend(entry.observe(&args, this.caller()).await);
        }
        report(failures)
    }

    pub async fn emit_parallel(self, args: E::Args) -> Result<(), DispatchError> {
        let (this, args) = self.checked(super::DispatchMode::Parallel, args)?;
        let failures = join_all(
            this.0
                .iter()
                .map(|entry| entry.observe(&args, this.caller())),
        )
        .await;
        report(failures.into_iter().flatten().collect())
    }

    pub async fn query(self, args: E::Args) -> Result<Option<E::Output>, DispatchError> {
        self.query_with(args, |_| true).await
    }

    pub fn query_sync_with(
        self,
        args: E::Args,
        predicate: impl Fn(&E::Output) -> bool,
    ) -> Result<Option<E::Output>, DispatchError> {
        let (this, args) = self.checked(super::DispatchMode::Bail, args)?;
        for entry in this.0.iter() {
            let Some(claimed) = entry.claim(this.caller(), |kind| {
                matches!(
                    kind,
                    ListenerKind::SyncResponder | ListenerKind::SyncCallback
                )
            }) else {
                continue;
            };
            let result = entry.invoke_sync(&claimed.claim, || match claimed.listener.0.as_ref() {
                Role::SyncResponder(callback) => callback(claimed.context.clone(), args.clone()),
                Role::SyncCallback(callback) => {
                    callback(claimed.context.clone(), args.clone()).map(Some)
                }
                _ => unreachable!(),
            });
            match result {
                Ok(Some(output)) => {
                    if let Some(output) = filter_response(output, &predicate)
                        .map_err(|error| DispatchError::Callbacks(vec![entry.failure(error)]))?
                    {
                        return Ok(Some(output));
                    }
                }
                Ok(None) => {}
                Err(error) => return Err(DispatchError::Callbacks(vec![entry.failure(error)])),
            }
        }
        Ok(None)
    }

    pub async fn query_with(
        self,
        args: E::Args,
        predicate: impl Fn(&E::Output) -> bool,
    ) -> Result<Option<E::Output>, DispatchError> {
        let (this, args) = self.checked(super::DispatchMode::Serial, args)?;
        for entry in this.0.iter() {
            let Some(claimed) = entry.claim(this.caller(), |kind| {
                matches!(
                    kind,
                    ListenerKind::Responder
                        | ListenerKind::SyncResponder
                        | ListenerKind::Callback
                        | ListenerKind::SyncCallback
                )
            }) else {
                continue;
            };
            let result = match claimed.listener.0.as_ref() {
                Role::Callback(callback) => {
                    entry
                        .invoke(&claimed.claim, || {
                            let future = callback(claimed.context.clone(), args.clone());
                            Box::pin(async move { future.await.map(Some) })
                        })
                        .await
                }
                Role::SyncCallback(callback) => entry.invoke_sync(&claimed.claim, || {
                    callback(claimed.context.clone(), args.clone()).map(Some)
                }),
                Role::Responder(callback) => {
                    entry
                        .invoke(&claimed.claim, || {
                            callback(claimed.context.clone(), args.clone())
                        })
                        .await
                }
                Role::SyncResponder(callback) => entry.invoke_sync(&claimed.claim, || {
                    callback(claimed.context.clone(), args.clone())
                }),
                _ => unreachable!("responder role fixed at registration"),
            };
            match result {
                Ok(Some(output)) => {
                    if let Some(output) = filter_response(output, &predicate)
                        .map_err(|error| DispatchError::Callbacks(vec![entry.failure(error)]))?
                    {
                        return Ok(Some(output));
                    }
                }
                Ok(None) => continue,
                Err(error) => return Err(DispatchError::Callbacks(vec![entry.failure(error)])),
            }
        }
        Ok(None)
    }

    pub async fn waterfall<F, Fut>(
        self,
        args: E::Args,
        terminal: F,
    ) -> Result<E::Output, DispatchError>
    where
        F: FnOnce(E::Args) -> Fut + Send + 'static,
        Fut: Future<Output = Result<E::Output, CallbackError>> + Send + 'static,
    {
        let (this, args) = self.checked(super::DispatchMode::Waterfall, args)?;
        let caller = this.caller().cloned();
        waterfall_step(
            this.0,
            caller,
            0,
            args,
            Box::new(move |arg| Box::pin(terminal(arg))),
        )
        .await
    }
}

type Terminal<E> =
    Box<dyn FnOnce(<E as Event>::Args) -> EventFuture<<E as Event>::Output> + Send + 'static>;

pub(super) fn filter_response<T>(
    output: T,
    predicate: &impl Fn(&T) -> bool,
) -> Result<Option<T>, CallbackError> {
    match contain_panic(|| predicate(&output)) {
        Ok(true) => Ok(Some(output)),
        Ok(false) => {
            contain_panic(|| drop(output))?;
            Ok(None)
        }
        Err(error) => {
            let _ = contain_panic(|| drop(output));
            Err(error)
        }
    }
}
type WaterfallFuture<E> =
    Pin<Box<dyn Future<Output = Result<<E as Event>::Output, DispatchError>> + Send + 'static>>;

fn waterfall_step<E: Event>(
    entries: Arc<[DispatchEntry<E>]>,
    caller: Option<Arc<crate::Context>>,
    mut cursor: usize,
    mut args: E::Args,
    terminal: Terminal<E>,
) -> WaterfallFuture<E> {
    Box::pin(async move {
        while let Some(entry) = entries.get(cursor) {
            cursor += 1;
            let Some(claimed) = entry.claim(caller.as_ref(), |kind| {
                matches!(kind, ListenerKind::Mapper | ListenerKind::Around)
            }) else {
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
                    let caller = caller.clone();
                    let executor = caller
                        .as_ref()
                        .map(|ctx| ctx.inner().microtasks.clone())
                        .unwrap_or_else(|| {
                            crate::microtask::Microtasks::new(tokio::runtime::Handle::current())
                        });
                    let next = EventNext::once(executor, move |args| {
                        Box::pin(async move {
                            waterfall_step(downstream, caller, cursor, args, terminal)
                                .await
                                .map_err(CallbackError::with_source)
                        })
                    });
                    return entry
                        .invoke(&claimed.claim, || {
                            callback(claimed.context.clone(), args, next)
                        })
                        .await
                        .map_err(|error| DispatchError::Callbacks(vec![entry.failure(error)]));
                }
                Role::Callback(_)
                | Role::SyncCallback(_)
                | Role::Observer(_)
                | Role::Responder(_)
                | Role::SyncObserver(_)
                | Role::SyncResponder(_) => {
                    unreachable!("listener role fixed at registration")
                }
            }
        }
        in_callback(None, || terminal(args))
            .await
            .map_err(DispatchError::Terminal)
    })
}

pub(super) async fn in_callback<'a, F, T>(
    owner: Option<FiberId>,
    start: F,
) -> Result<T, CallbackError>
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

pub(super) fn contain_panic<T>(operation: impl FnOnce() -> T) -> Result<T, CallbackError> {
    panic_boundary::run(operation).map_err(|_| CallbackError::new("event callback panicked"))
}

fn report(failures: Vec<CallbackFailure>) -> Result<(), DispatchError> {
    if failures.is_empty() {
        Ok(())
    } else {
        Err(DispatchError::Callbacks(failures))
    }
}
