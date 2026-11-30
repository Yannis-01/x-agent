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

/// Both admission policies share callback execution. Retained captures defer
/// consuming once until their callback actually begins.
#[derive(Clone, Copy)]
enum Admission {
    OnInvoke,
    Retained,
}

#[derive(Clone, Copy)]
enum Eligibility {
    Notification,
    Query,
    SyncQuery,
    Pipeline,
    Any,
}
impl Eligibility {
    fn accepts(self, kind: ListenerKind) -> bool {
        use ListenerKind::*;
        match self {
            Self::Notification => matches!(kind, Observer | SyncObserver | Callback | SyncCallback),
            Self::Query => matches!(kind, Responder | SyncResponder | Callback | SyncCallback),
            Self::SyncQuery => matches!(kind, SyncResponder | SyncCallback),
            Self::Pipeline => matches!(kind, Mapper | Around),
            Self::Any => true,
        }
    }
}

pub(super) struct Invocation<E: Event> {
    pending_wait: Option<crate::wait_graph::WaitEdge>,
    pub(super) entry: DispatchEntry<E>,
    claimed: ClaimedListener<E>,
    admission: Admission,
}
impl<E: Event> Invocation<E> {
    pub(super) fn retain_until(&mut self, node: crate::wait_graph::WaitNode) {
        self.pending_wait = Some(crate::wait_graph::WaitEdge::mandatory(
            Some(self.claimed.claim.node()),
            node,
        ));
    }
    fn begin(&mut self) {
        drop(self.pending_wait.take());
        if matches!(self.admission, Admission::Retained) {
            self.admission = Admission::OnInvoke;
            if self.entry.raw.options.is_once() {
                self.claimed.claim.consume_once();
            }
        }
    }
    pub(super) fn unsupported(&self, mode: super::DispatchMode) -> DispatchError {
        DispatchError::UnsupportedListener {
            registration: self.entry.raw.sequence(),
            kind: self.entry.raw.kind,
            mode,
        }
    }
    pub(super) fn sync_call(
        mut self,
        args: &E::Args,
        mode: super::DispatchMode,
    ) -> Result<Option<E::Output>, CallbackFailure> {
        self.sync_call_with(args, mode, |value| value)
    }
    fn sync_call_with<T>(
        &mut self,
        args: &E::Args,
        mode: super::DispatchMode,
        complete: impl FnOnce(Option<E::Output>) -> T,
    ) -> Result<T, CallbackFailure> {
        self.begin();
        self.entry
            .invoke_sync(&self.claimed.claim, || {
                let result = match self.claimed.listener.0.as_ref() {
                    Role::Sync(callback) => callback(self.claimed.context.clone(), args.clone()),
                    _ => Err(CallbackError::with_source(self.unsupported(mode))),
                };
                result.map(complete)
            })
            .map_err(|error| self.entry.failure(error))
    }
    pub(super) async fn call(
        mut self,
        args: &E::Args,
        mode: super::DispatchMode,
    ) -> Result<Option<E::Output>, CallbackFailure> {
        self.call_with(args, mode, |value| value).await
    }
    async fn call_with<T: Send>(
        &mut self,
        args: &E::Args,
        mode: super::DispatchMode,
        complete: impl FnOnce(Option<E::Output>) -> T + Send,
    ) -> Result<T, CallbackFailure> {
        if is_sync(self.entry.raw.kind) {
            return self.sync_call_with(args, mode, complete);
        }
        self.begin();
        let invocation = &*self;
        self.entry
            .invoke(&self.claimed.claim, || {
                Box::pin(async move {
                    let result = match invocation.claimed.listener.0.as_ref() {
                        Role::Async(callback) => {
                            callback(invocation.claimed.context.clone(), args.clone()).await
                        }
                        _ => Err(CallbackError::with_source(invocation.unsupported(mode))),
                    };
                    result.map(complete)
                })
            })
            .await
            .map_err(|error| self.entry.failure(error))
    }
    async fn observe(
        mut self,
        args: &E::Args,
        mode: super::DispatchMode,
    ) -> Option<CallbackFailure> {
        self.call_with(args, mode, drop).await.err()
    }
    pub(super) async fn map_args(&mut self, args: E::Args) -> Result<E::Args, CallbackError> {
        self.begin();
        let Role::Mapper(callback) = self.claimed.listener.0.as_ref() else {
            return Err(CallbackError::with_source(
                self.unsupported(super::DispatchMode::Waterfall),
            ));
        };
        self.entry
            .invoke(&self.claimed.claim, || {
                callback(self.claimed.context.clone(), args)
            })
            .await
    }
    pub(super) async fn around(
        &mut self,
        args: E::Args,
        next: EventNext<E>,
    ) -> Result<E::Output, CallbackError> {
        self.begin();
        let Role::Around(callback) = self.claimed.listener.0.as_ref() else {
            return Err(CallbackError::with_source(
                self.unsupported(super::DispatchMode::Waterfall),
            ));
        };
        self.entry
            .invoke(&self.claimed.claim, || {
                callback(self.claimed.context.clone(), args, next)
            })
            .await
    }
}

pub(super) fn is_sync(kind: ListenerKind) -> bool {
    matches!(
        kind,
        ListenerKind::SyncCallback | ListenerKind::SyncObserver | ListenerKind::SyncResponder
    )
}

impl<E: Event> DispatchEntry<E> {
    pub(super) fn new(raw: Arc<RawListener>) -> Self {
        Self {
            raw,
            event: PhantomData,
        }
    }

    pub(super) fn retain(&self, caller: Option<&Arc<crate::Context>>) -> Option<Invocation<E>> {
        self.admit(caller, Eligibility::Any, Admission::Retained)
    }

    fn admit(
        &self,
        caller: Option<&Arc<crate::Context>>,
        eligibility: Eligibility,
        admission: Admission,
    ) -> Option<Invocation<E>> {
        self.claim_with(
            caller,
            |kind| eligibility.accepts(kind),
            matches!(admission, Admission::Retained),
        )
        .map(|claimed| Invocation {
            pending_wait: None,
            entry: Self::new(self.raw.clone()),
            claimed,
            admission,
        })
    }

    fn claim_with(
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
        self.admit(caller, Eligibility::Notification, Admission::OnInvoke)?
            .observe(args, super::DispatchMode::NotifySerial)
            .await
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
        let selected = filter_entries(
            self.0.iter(),
            |entry| entry.raw.info(),
            &mut predicate,
            |entry| DispatchEntry::new(entry.raw.clone()),
        )?;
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
            if matches!(
                entry.raw.kind,
                ListenerKind::SyncObserver | ListenerKind::SyncCallback
            ) {
                let Some(mut invocation) = entry.admit(
                    this.caller(),
                    Eligibility::Notification,
                    Admission::OnInvoke,
                ) else {
                    continue;
                };
                let result = invocation.sync_call_with(&args, super::DispatchMode::Emit, drop);
                drop(invocation);
                if let Err(failure) = result {
                    if contained {
                        failed(failure);
                    } else {
                        return Err(DispatchError::Callbacks(vec![failure]));
                    }
                }
            } else if matches!(
                entry.raw.kind,
                ListenerKind::Observer | ListenerKind::Callback
            ) {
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
            let Some(mut invocation) =
                entry.admit(this.caller(), Eligibility::SyncQuery, Admission::OnInvoke)
            else {
                continue;
            };
            let result = invocation.sync_call_with(&args, super::DispatchMode::Bail, |value| value);
            match result {
                Ok(Some(output)) => {
                    if let Some(output) = filter_response(output, &predicate)
                        .map_err(|error| DispatchError::Callbacks(vec![entry.failure(error)]))?
                    {
                        return Ok(Some(output));
                    }
                }
                Ok(None) => {}
                Err(failure) => return Err(DispatchError::Callbacks(vec![failure])),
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
            let Some(mut invocation) =
                entry.admit(this.caller(), Eligibility::Query, Admission::OnInvoke)
            else {
                continue;
            };
            let result = invocation
                .call_with(&args, super::DispatchMode::Serial, |value| value)
                .await;
            match result {
                Ok(Some(output)) => {
                    if let Some(output) = filter_response(output, &predicate)
                        .map_err(|error| DispatchError::Callbacks(vec![entry.failure(error)]))?
                    {
                        return Ok(Some(output));
                    }
                }
                Ok(None) => continue,
                Err(failure) => return Err(DispatchError::Callbacks(vec![failure])),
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
            let Some(mut invocation) =
                entry.admit(caller.as_ref(), Eligibility::Pipeline, Admission::OnInvoke)
            else {
                continue;
            };
            match invocation.entry.raw.kind {
                ListenerKind::Mapper => {
                    args = invocation
                        .map_args(args)
                        .await
                        .map_err(|error| DispatchError::Callbacks(vec![entry.failure(error)]))?;
                }
                ListenerKind::Around => {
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
                    return invocation
                        .around(args, next)
                        .await
                        .map_err(|error| DispatchError::Callbacks(vec![entry.failure(error)]));
                }
                _ => unreachable!("listener role fixed at registration"),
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

pub(super) fn filter_entries<T, U>(
    entries: impl IntoIterator<Item = T>,
    info: impl Fn(&T) -> super::ListenerInfo,
    mut predicate: impl FnMut(&super::ListenerInfo) -> bool,
    selected: impl Fn(T) -> U,
) -> Result<Vec<U>, super::SelectionError> {
    let mut result = Vec::new();
    for entry in entries {
        if panic_boundary::run(|| predicate(&info(&entry)))
            .map_err(|_| super::SelectionError::PredicatePanicked)?
        {
            result.push(selected(entry));
        }
    }
    Ok(result)
}

pub(super) fn report(failures: Vec<CallbackFailure>) -> Result<(), DispatchError> {
    if failures.is_empty() {
        Ok(())
    } else {
        Err(DispatchError::Callbacks(failures))
    }
}
