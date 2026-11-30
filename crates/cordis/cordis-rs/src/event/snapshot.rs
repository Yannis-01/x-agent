//! Bound callbacks: selection and owner retention happen before publication.
use super::SyncInvocation;
use super::dispatch::{
    Invocation, contain_panic, filter_entries, filter_response, is_sync, report,
};
use super::{
    CallbackError, CallbackFailure, DispatchError, DispatchMode, Event, EventDispatch, EventNext,
    ListenerInfo, ListenerKind,
};
use crate::{BailResult, BailValue};
use futures_util::future::join_all;
use std::{
    collections::VecDeque,
    future::Future,
    sync::{Arc, Mutex},
};

/// A checked, bound callback snapshot, the typed counterpart of events.dispatch.
/// Dropping it abandons uncalled callbacks without consuming once. Keep snapshots
/// short-lived: waiting for a captured owner's retirement would wait on yourself.
pub struct Dispatch<E: Event> {
    entries: Vec<Invocation<E>>,
    args: E::Args,
    mode: DispatchMode,
    context: crate::Context,
}

impl<E: Event> Dispatch<E> {
    pub(crate) fn into_sync_callbacks(self) -> Vec<SyncInvocation<E>> {
        self.entries
            .into_iter()
            .map(|bound| {
                Box::new(move |args| {
                    bound
                        .sync_call(&args, DispatchMode::Bail)
                        .map_err(|failure| DispatchError::Callbacks(vec![failure]))
                }) as SyncInvocation<E>
            })
            .collect()
    }
    pub(crate) fn bind(
        selection: EventDispatch<E>,
        args: E::Args,
        mode: DispatchMode,
        context: crate::Context,
    ) -> Self {
        let entries = selection
            .0
            .iter()
            .filter_map(|entry| entry.retain(selection.caller()))
            .collect();
        Self {
            entries,
            args,
            mode,
            context,
        }
    }

    pub fn listeners(&self) -> impl ExactSizeIterator<Item = ListenerInfo> + '_ {
        self.entries.iter().map(|bound| bound.entry.raw.info())
    }
    pub fn len(&self) -> usize {
        self.entries.len()
    }
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
    /// Arguments after dispatch checks, before any captured callback executes.
    pub fn args(&self) -> &E::Args {
        &self.args
    }

    /// Filter captured registrations outside framework locks. Rejected callbacks
    /// release their retention immediately and do not consume once.
    pub fn filter(
        mut self,
        mut predicate: impl FnMut(&ListenerInfo) -> bool,
    ) -> Result<Self, super::SelectionError> {
        self.entries = filter_entries(
            self.entries,
            |bound| bound.entry.raw.info(),
            &mut predicate,
            std::convert::identity,
        )?;
        Ok(self)
    }

    fn check_mode(&self, expected: DispatchMode) -> Result<(), DispatchError> {
        if self.mode == expected {
            Ok(())
        } else {
            Err(DispatchError::WrongMode {
                prepared: self.mode,
                requested: expected,
            })
        }
    }

    /// Synchronous callbacks run before return; async prefixes are polled now
    /// and suspended tails continue on the originating runtime.
    pub fn emit(self) -> Result<(), DispatchError> {
        let logger = self.context.named_logger("cordis.events");
        self.emit_inner(false, move |failure| {
            logger.warn(format!(
                "event {} listener {} failed: {}",
                E::NAME,
                failure.registration,
                failure.error
            ));
        })
    }

    /// Notification helper for domains that isolate each listener's failure.
    /// Ordinary emit retains synchronous fail-fast behavior.
    pub fn emit_contained(
        self,
        failed: impl Fn(CallbackFailure) + Send + Sync + 'static,
    ) -> Result<(), DispatchError> {
        self.emit_inner(true, failed)
    }

    fn emit_inner(
        self,
        contained: bool,
        failed: impl Fn(CallbackFailure) + Send + Sync + 'static,
    ) -> Result<(), DispatchError> {
        let _turn = self.context.inner().microtasks.enter();
        self.check_mode(DispatchMode::Emit)?;
        let failed: Arc<dyn Fn(CallbackFailure) + Send + Sync> = Arc::new(move |failure| {
            let _ = contain_panic(|| failed(failure));
        });
        let args = Arc::new(self.args);
        for bound in self.entries {
            let registration = bound.entry.raw.sequence();
            if is_sync(bound.entry.raw.kind) {
                let result = bound
                    .sync_call(&args, DispatchMode::Emit)
                    .and_then(|value| discard(value, registration));
                if let Err(failure) = result {
                    if !contained {
                        return Err(DispatchError::Callbacks(vec![failure]));
                    }
                    failed(failure);
                }
            } else if matches!(
                bound.entry.raw.kind,
                ListenerKind::Callback | ListenerKind::Observer | ListenerKind::Responder
            ) {
                let args = args.clone();
                let failed = failed.clone();
                let future = crate::execution::detached(async move {
                    let result = bound
                        .call(&args, DispatchMode::Emit)
                        .await
                        .and_then(|value| discard(value, registration));
                    crate::microtask::checkpoint().await;
                    if let Err(failure) = result {
                        failed(failure);
                    }
                });
                let _call = crate::execution::start(&self.context.inner().microtasks, future);
            } else {
                return Err(bound.unsupported(DispatchMode::Emit));
            }
        }
        Ok(())
    }

    pub fn parallel(self) -> impl Future<Output = Result<(), DispatchError>> + Send + 'static {
        let executor = self.context.inner().microtasks.clone();
        started(crate::execution::start(&executor, self.parallel_inner()))
    }

    async fn parallel_inner(self) -> Result<(), DispatchError> {
        self.check_mode(DispatchMode::Parallel)?;
        let results = join_all(self.entries.into_iter().map(|bound| {
            let registration = bound.entry.raw.sequence();
            let args = &self.args;
            async move {
                let result = bound.call(args, DispatchMode::Parallel).await;
                crate::microtask::checkpoint().await;
                result.and_then(|value| discard(value, registration))
            }
        }))
        .await;
        crate::microtask::checkpoint().await;
        report(results.into_iter().filter_map(Result::err).collect())
    }

    pub fn serial(
        self,
    ) -> impl Future<Output = Result<Option<E::Output>, DispatchError>> + Send + 'static
    where
        E::Output: BailValue,
    {
        let executor = self.context.inner().microtasks.clone();
        started(crate::execution::start(&executor, self.serial_inner()))
    }

    async fn serial_inner(self) -> Result<Option<E::Output>, DispatchError>
    where
        E::Output: BailValue,
    {
        self.check_mode(DispatchMode::Serial)?;
        let token = Arc::new(());
        let node = crate::wait_graph::WaitNode::Task(Arc::as_ptr(&token) as usize);
        let mut entries = self.entries;
        for bound in &mut entries {
            bound.retain_until(node);
        }
        let parent =
            crate::wait_graph::WaitEdge::mandatory(crate::wait_graph::WaitNode::current(), node);
        crate::execution::in_node(node, async move {
            let (_token, _parent) = (token, parent);
            for bound in entries {
                let value = bound
                    .call(&self.args, DispatchMode::Serial)
                    .await
                    .map_err(|failure| DispatchError::Callbacks(vec![failure]))?;
                crate::microtask::checkpoint().await;
                if let Some(value) = value
                    && let Some(value) = filter_response(value, &BailValue::is_bailed)
                        .map_err(DispatchError::Terminal)?
                {
                    return Ok(Some(value));
                }
            }
            Ok(None)
        })
        .await
    }

    /// Return the first synchronous value or Promise, without awaiting it.
    pub fn bail(self) -> Result<BailResult<E::Output>, DispatchError>
    where
        E::Output: BailValue,
    {
        let _turn = self.context.inner().microtasks.enter();
        self.check_mode(DispatchMode::Bail)?;
        for bound in self.entries {
            if matches!(
                bound.entry.raw.kind,
                ListenerKind::Callback | ListenerKind::Observer | ListenerKind::Responder
            ) {
                let args = self.args.clone();
                let future = async move {
                    bound
                        .call(&args, DispatchMode::Bail)
                        .await
                        .map_err(|failure| DispatchError::Callbacks(vec![failure]))
                };
                return Ok(BailResult::Promise(Box::pin(started(
                    crate::execution::start(&self.context.inner().microtasks, future),
                ))));
            }
            if !matches!(
                bound.entry.raw.kind,
                ListenerKind::SyncCallback
                    | ListenerKind::SyncObserver
                    | ListenerKind::SyncResponder
            ) {
                return Err(bound.unsupported(DispatchMode::Bail));
            }
            let value = bound
                .sync_call(&self.args, DispatchMode::Bail)
                .map_err(|failure| DispatchError::Callbacks(vec![failure]))?;
            if let Some(value) = value
                && let Some(value) = filter_response(value, &BailValue::is_bailed)
                    .map_err(DispatchError::Terminal)?
            {
                return Ok(BailResult::Value(Some(value)));
            }
        }
        Ok(BailResult::Value(None))
    }

    pub fn waterfall<F, Fut>(
        self,
        terminal: F,
    ) -> impl Future<Output = Result<E::Output, DispatchError>> + Send + 'static
    where
        F: Fn(E::Args) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<E::Output, CallbackError>> + Send + 'static,
    {
        let executor = self.context.inner().microtasks.clone();
        started(crate::execution::start(
            &executor,
            self.waterfall_inner(terminal),
        ))
    }

    async fn waterfall_inner<F, Fut>(self, terminal: F) -> Result<E::Output, DispatchError>
    where
        F: Fn(E::Args) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<E::Output, CallbackError>> + Send + 'static,
    {
        self.check_mode(DispatchMode::Waterfall)?;
        let node = crate::wait_graph::WaitNode::dispatch();
        let mut entries = self.entries;
        for bound in &mut entries {
            bound.retain_until(node);
        }
        let parent =
            crate::wait_graph::WaitEdge::mandatory(crate::wait_graph::WaitNode::current(), node);
        let chain = Arc::new(Chain {
            entries: Mutex::new(entries.into()),
            terminal: Box::new(move |args| Box::pin(terminal(args))),
            executor: self.context.inner().microtasks.clone(),
            _parent: parent,
        });
        crate::execution::in_node(node, waterfall(chain, self.args))
            .await
            .map_err(DispatchError::Terminal)
    }
}

fn discard<T>(value: Option<T>, registration: u64) -> Result<(), CallbackFailure> {
    contain_panic(|| drop(value)).map_err(|error| CallbackFailure {
        registration,
        error,
    })
}

type Terminal<E> =
    Box<dyn Fn(<E as Event>::Args) -> super::EventFuture<<E as Event>::Output> + Send + Sync>;
struct Chain<E: Event> {
    entries: Mutex<VecDeque<Invocation<E>>>,
    terminal: Terminal<E>,
    executor: crate::microtask::Microtasks,
    _parent: crate::wait_graph::WaitEdge,
}
fn waterfall<E: Event>(chain: Arc<Chain<E>>, mut args: E::Args) -> super::EventFuture<E::Output> {
    Box::pin(async move {
        loop {
            let bound = chain.entries.lock().unwrap().pop_front();
            let Some(mut bound) = bound else {
                break;
            };
            match bound.entry.raw.kind {
                ListenerKind::Around => {
                    let downstream = chain.clone();
                    let next = EventNext::new(chain.executor.clone(), move |args| {
                        waterfall(downstream.clone(), args)
                    });
                    return bound.around(args, next).await;
                }
                ListenerKind::Mapper => {
                    args = bound.map_args(args).await?;
                }
                _ => {
                    return bound
                        .call(&args, DispatchMode::Waterfall)
                        .await
                        .map_err(|failure| failure.error)?
                        .ok_or_else(|| {
                            CallbackError::new("waterfall listener returned no typed value; use Listener::new/sync with an Option output")
                        });
                }
            }
        }
        super::dispatch::in_callback(None, || (chain.terminal)(args)).await
    })
}

async fn started<T>(
    call: impl Future<Output = Result<Result<T, DispatchError>, crate::microtask::Stopped>>,
) -> Result<T, DispatchError> {
    call.await.map_err(|error| {
        DispatchError::Terminal(CallbackError::new(format!(
            "event operation stopped: {error}"
        )))
    })?
}
