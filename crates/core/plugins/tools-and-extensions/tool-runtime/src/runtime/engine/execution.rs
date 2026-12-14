//! Effectful work stays owned until its actual callbacks and continuations end.
use super::*;
use crate::runtime::registry::Entry;
use cordis_plugin_sdk::{CallbackError, DispatchMode, EventNext, EventRouting, ListenerCall};
use tokio::sync::Notify;
use tool_execution_contracts::{
    ToolDelegateEvent, ToolDelegation, ToolExecuteEvent, ToolExecuteRequest,
};

#[derive(Debug)]
struct ControlStop(ToolRuntimeError);
impl std::fmt::Display for ControlStop {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "execution control receipt retired: {}", self.0)
    }
}
impl std::error::Error for ControlStop {}
enum EffectError {
    Actual(ToolRuntimeError),
    Stopped(ToolRuntimeError),
}
impl From<ToolRuntimeError> for EffectError {
    fn from(error: ToolRuntimeError) -> Self {
        Self::Actual(error)
    }
}
impl EffectError {
    fn callback(self) -> CallbackError {
        match self {
            Self::Actual(error) => CallbackError::with_source(error),
            Self::Stopped(error) => CallbackError::with_source(ControlStop(error)),
        }
    }
}
pub(in crate::runtime) fn is_control_stop(error: &(dyn std::error::Error + 'static)) -> bool {
    if error.is::<ControlStop>() {
        return true;
    }
    if let Some(cordis_plugin_sdk::DispatchError::Callbacks(failures)) =
        error.downcast_ref::<cordis_plugin_sdk::DispatchError>()
    {
        return !failures.is_empty()
            && failures
                .iter()
                .all(|failure| is_control_stop(&failure.error));
    }
    error.source().is_some_and(is_control_stop)
}

#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Stage {
    Around,
    Delegate,
}
struct RequestBinding {
    session: Arc<Session>,
    input: Arc<ToolExecutionInput>,
}
pub(crate) struct Session {
    engine: Arc<RuntimeEngine>,
    call: Arc<Call>,
    data: Arc<ToolPreparedData>,
    entry: Arc<Entry>,
    input: Arc<ToolPolicyInput>,
    state: Mutex<State>,
    changed: Notify,
}
struct State {
    sealed: bool,
    error: Option<ToolRuntimeError>,
    stop: Option<ToolRuntimeError>,
    denial: Option<ToolBodyOutput>,
    deadline: Instant,
    active: usize,
    layers: Vec<Arc<()>>,
    terminal: bool,
    effects: Vec<EffectReceipt>,
}
struct EffectReceipt;
impl State {
    fn closed(&self) -> bool {
        self.sealed || self.error.is_some() || self.stop.is_some() || self.denial.is_some()
    }
}
impl Session {
    fn lock(&self) -> Result<std::sync::MutexGuard<'_, State>, ToolRuntimeError> {
        self.state.lock().map_err(|_| ToolRuntimeError::Unavailable)
    }
    /// The call as before policies saw it: caller, effective arguments and
    /// origin. Environment contributors receive the same view.
    pub(in crate::runtime) fn policy_input(&self) -> &Arc<ToolPolicyInput> {
        &self.input
    }
    /// The runtime view environment contributors are dispatched through.
    pub(in crate::runtime) fn events(&self) -> &cordis_plugin_sdk::Context {
        &self.engine.context
    }
    /// How often a waiting stage checks whether its call was cancelled.
    pub(in crate::runtime) fn poll_interval(&self) -> std::time::Duration {
        self.engine.host.limits.cancellation_poll
    }
    fn boundary(&self) -> Result<(), ToolRuntimeError> {
        self.engine.require_active()?;
        self.engine.registry.check_required_rewrites(
            self.call.context.access(),
            self.entry.definition.required_rewrites(),
            self.call
                .rewrite_registrations
                .get()
                .ok_or(ToolRuntimeError::InvalidPreparation)?,
        )?;

        if self.call.context.request().is_cancelled() {
            return Err(ToolRuntimeError::Cancelled);
        }
        let state = self.lock()?;
        if Instant::now() >= state.deadline {
            return Err(ToolRuntimeError::Timeout);
        }
        if let Some(error) = &state.stop {
            return Err(error.clone());
        }
        if self.call.signal.is_cancelled() && state.denial.is_none() && state.error.is_none() {
            return Err(ToolRuntimeError::Cancelled);
        }
        Ok(())
    }
    fn new_work(&self) -> Result<(), ToolRuntimeError> {
        if let Err(error) = self.boundary() {
            self.stop(error.clone());
            return Err(error);
        }
        let state = self.lock()?;
        if state.closed() || state.terminal {
            return Err(state
                .error
                .clone()
                .or_else(|| state.stop.clone())
                .unwrap_or(ToolRuntimeError::Unavailable));
        }
        Ok(())
    }
    fn fail(&self, error: ToolRuntimeError) {
        if let Ok(mut state) = self.state.lock()
            && state.error.is_none()
        {
            state.error = Some(error);
        }
        self.call.signal.cancel();
        self.changed.notify_waiters();
    }
    fn stop(&self, error: ToolRuntimeError) {
        if let Ok(mut state) = self.state.lock()
            && state.stop.is_none()
        {
            state.stop = Some(error);
        }
        self.call.signal.cancel();
        self.changed.notify_waiters();
    }
    fn dispatch_error(&self, detail: &str) -> ToolRuntimeError {
        self.state
            .lock()
            .ok()
            .and_then(|state| state.stop.clone())
            .unwrap_or_else(|| ToolRuntimeError::Execution {
                detail: detail.into(),
            })
    }
    fn record(&self, result: &Result<ToolBodyOutput, ToolRuntimeError>) {
        match result {
            Err(error) => self.fail(error.clone()),
            Ok(denial @ ToolBodyOutput::Denied { .. }) => {
                if let Ok(mut state) = self.state.lock()
                    && state.denial.is_none()
                {
                    state.denial = Some(denial.clone());
                }
                self.call.signal.cancel();
                self.changed.notify_waiters();
            }
            _ => {}
        }
    }
    fn record_callback(&self, result: &Result<ToolBodyOutput, ToolRuntimeError>) {
        if result.is_err() {
            self.call.execution_exception.store(true, Ordering::Release);
        }
        self.record(result);
    }
    fn record_dispatch(&self, result: &Result<ToolBodyOutput, ToolRuntimeError>) {
        // A retiring native listener releases only its control wait. Its
        // separately owned callback reports the actual result on join.
        if result.is_err() && self.state.lock().is_ok_and(|state| state.stop.is_some()) {
            return;
        }
        self.record(result);
    }
    async fn effect<F>(
        self: &Arc<Self>,
        _stage: Stage,
        factory: F,
    ) -> Result<ToolBodyOutput, EffectError>
    where
        F: FnOnce() -> ToolBodyFuture + Send + 'static,
    {
        let permit = self
            .engine
            .host
            .reserve_callback(self.engine.generation.clone(), self.call.owner.clone())?;
        let (returned, mut receiver) = watch::channel(None);
        {
            let mut state = match self.lock() {
                Ok(state) => state,
                Err(error) => {
                    permit.complete();
                    return Err(error.into());
                }
            };
            let Some(active) = state.active.checked_add(1) else {
                drop(state);
                permit.complete();
                return Err(ToolRuntimeError::Unavailable.into());
            };
            state.active = active;
            state.effects.push(EffectReceipt);
        }
        let active = Active {
            session: self.clone(),
            succeeded: true,
        };
        let running = self.clone();
        let worker = self.engine.host.executor.spawn(in_call_owner(
            Arc::downgrade(&self.engine.host),
            self.call.owner.clone(),
            async move {
                if let Err(error) = running.boundary() {
                    return (false, Err(error));
                }
                // Around itself can be effectful. Handled was claimed before this
                // point; only actual callback entry marks execution as started.
                running.call.started.store(true, Ordering::Release);
                let result = AssertUnwindSafe(async move { factory().await })
                    .catch_unwind()
                    .await
                    .unwrap_or_else(|_| {
                        Err(ToolRuntimeError::Execution {
                            detail: "execution callback panicked".into(),
                        })
                    });
                (true, result)
            },
        ));
        let observing = self.clone();
        self.engine.host.executor.spawn(in_call_owner(
            Arc::downgrade(&self.engine.host),
            self.call.owner.clone(),
            async move {
                let (entered, result) = worker.await.unwrap_or_else(|_| {
                    (
                        true,
                        Err(ToolRuntimeError::Execution {
                            detail: "execution callback worker stopped".into(),
                        }),
                    )
                });
                if entered {
                    observing.record_callback(&result);
                } else {
                    observing.record_dispatch(&result);
                }
                // Join proves actual future/capture destruction. Neither the
                // native control receipt nor a timeout can release these slots.
                permit.complete();
                returned.send_replace(Some(result));
                drop(returned);
                drop(active);
                drop(observing);
            },
        ));
        loop {
            if let Some(result) = receiver.borrow_and_update().clone() {
                return result.map_err(EffectError::Actual);
            }
            tokio::select! {
                biased;
                changed=receiver.changed()=>{if changed.is_err(){return Err(EffectError::Actual(ToolRuntimeError::Unavailable));}},
                _=self.engine.cancellation.cancelled()=>{self.stop(ToolRuntimeError::Unavailable);return Err(EffectError::Stopped(ToolRuntimeError::Unavailable));},
            }
        }
    }
    fn begin(self: &Arc<Self>, stage: Stage, layer: &Arc<()>) -> Result<Active, ToolRuntimeError> {
        let _ = stage;
        self.new_work()?;
        let mut state = self.lock()?;
        if state.closed()
            || state.terminal
            || state
                .layers
                .iter()
                .any(|previous| Arc::ptr_eq(previous, layer))
        {
            drop(state);
            self.fail(ToolRuntimeError::Unavailable);
            return Err(ToolRuntimeError::Unavailable);
        }
        state.active = state
            .active
            .checked_add(1)
            .ok_or(ToolRuntimeError::Unavailable)?;
        state.layers.push(layer.clone());
        Ok(Active {
            session: self.clone(),
            succeeded: false,
        })
    }
    fn session_of(request: &ToolExecuteRequest) -> Result<Arc<Session>, CallbackError> {
        request
            .binding::<Arc<RequestBinding>>()
            .map(|bound| bound.session.clone())
            .ok_or_else(|| CallbackError::new("missing execution binding"))
    }
    fn session_input(
        request: &ToolExecuteRequest,
    ) -> Result<Arc<ToolExecutionInput>, CallbackError> {
        request
            .binding::<Arc<RequestBinding>>()
            .map(|bound| bound.input.clone())
            .ok_or_else(|| CallbackError::new("missing execution binding"))
    }
    fn request_next(self: &Arc<Self>) -> Result<ToolExecuteRequest, ToolRuntimeError> {
        let input = Arc::new(ToolExecutionInput::new(
            self.input.clone(),
            self.lock()?.deadline,
            self.call.feedback(&self.engine),
        ));
        Ok(ToolExecuteRequest::new(
            input.clone(),
            Arc::new(RequestBinding {
                session: self.clone(),
                input,
            }),
        ))
    }
    fn tighten(
        &self,
        current: Instant,
        requested: Option<Instant>,
    ) -> Result<(), ToolRuntimeError> {
        self.new_work()?;
        if let Some(requested) = requested {
            let mut state = self.lock()?;
            if requested > current || requested > state.deadline {
                drop(state);
                let error = ToolRuntimeError::Execution {
                    detail: "execution deadline cannot be extended".into(),
                };
                self.call.execution_exception.store(true, Ordering::Release);
                self.fail(error.clone());
                return Err(error);
            }
            state.deadline = requested;
            drop(state);
            self.changed.notify_waiters();
        }
        Ok(())
    }
    fn claim(self: &Arc<Self>, own: bool) -> Result<Option<Active>, ToolRuntimeError> {
        self.new_work()?;
        let mut state = self.lock()?;
        if state.closed() || state.terminal {
            return Err(state.error.clone().unwrap_or(ToolRuntimeError::Unavailable));
        }
        if own {
            state.active = state
                .active
                .checked_add(1)
                .ok_or(ToolRuntimeError::Unavailable)?;
        }
        state.terminal = true;
        if own {
            self.call.started.store(true, Ordering::Release);
        }
        Ok(own.then(|| Active {
            session: self.clone(),
            succeeded: false,
        }))
    }
    pub(crate) async fn around(
        request: ToolExecuteRequest,
        handler: ToolAroundHandler,
        next: EventNext<ToolExecuteEvent>,
    ) -> Result<ToolBodyOutput, CallbackError> {
        let session = Self::session_of(&request)?;
        let input = Self::session_input(&request)?;
        let working = session.clone();
        session
            .effect(Stage::Around, move || {
                Box::pin(async move {
                    let session = working;
                    let frame = Arc::new(Frame {
                        closed: AtomicBool::new(false),
                        next: Mutex::new(Some(next)),
                    });
                    let _close = CloseFrame(frame.clone());
                    let current = input.deadline();
                    let weak = Arc::downgrade(&session);
                    let continuation = ToolExecuteNext::new(move |deadline| {
                        let Some(session) = weak.upgrade() else {
                            return Box::pin(async { Err(ToolRuntimeError::Unavailable) });
                        };
                        let next = {
                            let Ok(mut slot) = frame.next.lock() else {
                                return Box::pin(async { Err(ToolRuntimeError::Unavailable) });
                            };
                            if frame.closed.load(Ordering::Acquire) {
                                None
                            } else {
                                slot.take()
                            }
                        };
                        let Some(next) = next else {
                            return Box::pin(async {
                                Err(ToolRuntimeError::Execution {
                                    detail: "execution continuation already used or closed".into(),
                                })
                            });
                        };
                        if let Err(error) = session.tighten(current, deadline) {
                            return Box::pin(async move { Err(error) });
                        }
                        // Native next starts owned work now, before the returned waiter can
                        // be dropped by an outer callback. Never spawn a second body here.
                        let request = match session.request_next() {
                            Ok(request) => request,
                            Err(error) => return Box::pin(async move { Err(error) }),
                        };
                        let wait = next.run(request);
                        Box::pin(async move {
                            wait.await.map_err(|_| ToolRuntimeError::Execution {
                                detail: "execution continuation failed".into(),
                            })
                        })
                    });
                    handler(input, continuation).await
                })
            })
            .await
            .map_err(EffectError::callback)
    }
    pub(crate) async fn delegate(
        request: ToolExecuteRequest,
        handler: ToolDelegateHandler,
    ) -> Result<Option<ToolBodyOutput>, CallbackError> {
        let session = Self::session_of(&request)?;
        let input = Self::session_input(&request)?;
        let route = std::panic::catch_unwind(AssertUnwindSafe(|| handler(input)))
            .unwrap_or_else(|_| {
                Err(ToolRuntimeError::Execution {
                    detail: "delegate selector panicked".into(),
                })
            })
            .map_err(|error| {
                session
                    .call
                    .execution_exception
                    .store(true, Ordering::Release);
                session.fail(error.clone());
                CallbackError::with_source(error)
            })?;
        match route {
            ToolDelegateRoute::NotHandled => Ok(None),
            ToolDelegateRoute::Handled(future) => {
                session.claim(false).map_err(CallbackError::with_source)?;
                let result = session.effect(Stage::Delegate, move || future).await;
                result.map(Some).map_err(EffectError::callback)
            }
        }
    }
    pub(crate) async fn intercept(
        stage: Stage,
        layer: Arc<()>,
        call: ListenerCall,
    ) -> Result<cordis_plugin_sdk::ListenerResult, CallbackError> {
        let request = call
            .args::<ToolExecuteRequest>()
            .ok_or_else(|| CallbackError::new("missing execution input"))?;
        let session = Self::session_of(request)?;
        let mut active = session
            .begin(stage, &layer)
            .map_err(CallbackError::with_source)?;
        let result = AssertUnwindSafe(async {
            if stage == Stage::Around {
                let result = call.run()?.resolve::<ToolBodyOutput>().await?;
                session.record(&Ok(result.clone()));
                Ok(cordis_plugin_sdk::ListenerResult::value(result))
            } else {
                let result = call.run()?.resolve::<ToolDelegation>().await?;
                if let ToolDelegation::Handled(output) = &result {
                    session.record(&Ok(output.clone()));
                }
                Ok(cordis_plugin_sdk::ListenerResult::value(result))
            }
        })
        .catch_unwind()
        .await
        .unwrap_or_else(|_| {
            session
                .call
                .execution_exception
                .store(true, Ordering::Release);
            Err(CallbackError::new("execution callback panicked"))
        });
        let control_stop = result
            .as_ref()
            .err()
            .is_some_and(|error| is_control_stop(error));
        active.succeeded = result.is_ok() || control_stop;
        if result.is_err() && !control_stop {
            session.fail(session.dispatch_error("execution extension failed"));
        }
        result
    }
    async fn monitor(&self) -> ToolRuntimeError {
        let mut tick = tokio::time::interval(self.engine.host.limits.cancellation_poll);
        loop {
            let changed = self.changed.notified();
            tokio::pin!(changed);
            changed.as_mut().enable();
            if let Err(error) = self.boundary() {
                return error;
            }
            let deadline = self
                .lock()
                .map(|state| state.deadline)
                .unwrap_or_else(|_| Instant::now());
            tokio::select! {biased;_=tokio::time::sleep_until(tokio::time::Instant::from_std(deadline))=>{},_=changed=>{},_=tick.tick()=>{}}
        }
    }
    async fn drain(&self) {
        loop {
            let changed = self.changed.notified();
            tokio::pin!(changed);
            changed.as_mut().enable();
            {
                let Ok(mut state) = self.state.lock() else {
                    return;
                };
                if state.active == 0 {
                    state.sealed = true;
                    return;
                }
            }
            changed.await;
        }
    }
    fn around_chain(self: Arc<Self>) -> ToolBodyFuture {
        Box::pin(async move {
            self.new_work()?;
            let request = self.request_bound()?;
            let selected = self
                .engine
                .context
                .with_event_routing(EventRouting::Broadcast)
                .events()
                .dispatch::<ToolExecuteEvent>(DispatchMode::Waterfall, request.clone())
                .map_err(|_| ToolRuntimeError::Unavailable)?;
            let tail = self.clone();
            let result = selected
                .waterfall(move |_request| {
                    let tail = tail.clone();
                    async move {
                        tail.delegate_chain()
                            .await
                            .map_err(CallbackError::with_source)
                    }
                })
                .await
                .map_err(|error| {
                    let failure = self.dispatch_error("around dispatch failed");
                    if !is_control_stop(&error) {
                        self.fail(failure.clone());
                    }
                    failure
                });
            self.record_dispatch(&result);
            result
        })
    }
    fn delegate_chain(self: Arc<Self>) -> ToolBodyFuture {
        Box::pin(async move {
            self.new_work()?;
            let request = self.request_bound()?;
            let selected = self
                .engine
                .context
                .with_event_routing(EventRouting::Broadcast)
                .events()
                .dispatch::<ToolDelegateEvent>(DispatchMode::Waterfall, request.clone())
                .map_err(|_| ToolRuntimeError::Unavailable)?;
            let tail = self.clone();
            let result = selected
                .waterfall(move |_request| {
                    let tail = tail.clone();
                    async move {
                        match tail.dispatch_local().await {
                            Ok(Some(output)) => Ok(ToolDelegation::Handled(output)),
                            Ok(None) => Err(CallbackError::new("no delegate handled the call")),
                            Err(error) => Err(CallbackError::with_source(error)),
                        }
                    }
                })
                .await
                .map_err(|error| {
                    let failure = self.dispatch_error("delegate dispatch failed");
                    if !is_control_stop(&error) {
                        self.fail(failure.clone());
                    }
                    failure
                });
            match result {
                Ok(ToolDelegation::Handled(output)) => Ok(output),
                Ok(ToolDelegation::NotHandled) => Err(ToolRuntimeError::Unavailable),
                Err(error) => Err(error),
            }
        })
    }
    async fn dispatch_local(self: Arc<Self>) -> Result<Option<ToolBodyOutput>, ToolRuntimeError> {
        let mut active = self.claim(true)?.expect("local owner");
        // Contributors run once the call is approved and its arguments are
        // final, and before the body starts any process.
        let environment = super::super::environment::evaluate(&self).await?;
        let mut request = self.call.fused.request().clone();
        request.deadline = self.lock()?.deadline;
        let _context = ToolCallContext::new(request, self.call.context.access().clone())?;
        let fused = self.call.fused.clone().with_environment(environment);
        let data = ToolPreparedData::new(
            self.call.call.clone(),
            self.call.effective.get().expect("prepared").clone(),
            fused,
            self.call.info.get().expect("registered").clone(),
            self.data.mode(),
        )
        .with_rewrite_report(*self.data.rewrite_report());
        let result = in_call_owner(
            Arc::downgrade(&self.engine.host),
            self.call.owner.clone(),
            async {
                let future = std::panic::catch_unwind(AssertUnwindSafe(|| {
                    self.entry
                        .definition
                        .execute(ToolExecution::new(data, self.call.feedback(&self.engine)))
                }))
                .map_err(|_| ToolRuntimeError::Execution {
                    detail: "tool executor panicked".into(),
                });
                match future {
                    Ok(future) => {
                        self.engine
                            .callback(
                                &self.call,
                                future,
                                ToolRuntimeError::Execution {
                                    detail: "tool executor panicked".into(),
                                },
                            )
                            .await
                    }
                    Err(error) => Err(error),
                }
            },
        )
        .await;
        self.record_callback(&result);
        active.succeeded = result.is_ok();
        result.map(Some)
    }
    fn request_bound(self: &Arc<Self>) -> Result<ToolExecuteRequest, ToolRuntimeError> {
        let input = Arc::new(ToolExecutionInput::new(
            self.input.clone(),
            self.lock()?.deadline,
            self.call.feedback(&self.engine),
        ));
        Ok(ToolExecuteRequest::new(
            input.clone(),
            Arc::new(RequestBinding {
                session: self.clone(),
                input: input.clone(),
            }),
        ))
    }
}
struct Active {
    session: Arc<Session>,
    succeeded: bool,
}
impl Drop for Active {
    fn drop(&mut self) {
        if let Ok(mut state) = self.session.state.lock() {
            if !self.succeeded && state.error.is_none() {
                state.error =
                    Some(
                        state
                            .stop
                            .clone()
                            .unwrap_or_else(|| ToolRuntimeError::Execution {
                                detail: "execution layer stopped".into(),
                            }),
                    );
            }
            if state.active == 0 {
                state.error = Some(ToolRuntimeError::Unavailable);
            } else {
                state.active -= 1;
            }
        }
        self.session.changed.notify_waiters();
    }
}
struct Frame {
    closed: AtomicBool,
    next: Mutex<Option<EventNext<ToolExecuteEvent>>>,
}
struct CloseFrame(Arc<Frame>);
impl Drop for CloseFrame {
    fn drop(&mut self) {
        self.0.closed.store(true, Ordering::Release);
        let unused = self.0.next.lock().ok().and_then(|mut slot| slot.take());
        drop(unused);
    }
}
impl RuntimeEngine {
    pub(super) async fn execute_stage(
        &self,
        call: Arc<Call>,
        data: Arc<ToolPreparedData>,
        entry: Arc<Entry>,
        input: Arc<ToolPolicyInput>,
    ) -> Result<ToolBodyOutput, ToolRuntimeError> {
        let session = Arc::new(Session {
            engine: self.myself.upgrade().ok_or(ToolRuntimeError::Unavailable)?,
            state: Mutex::new(State {
                sealed: false,
                error: None,
                stop: None,
                denial: None,
                deadline: call.context.request().deadline,
                active: 0,
                layers: Vec::new(),
                terminal: false,
                effects: Vec::new(),
            }),
            call,
            data,
            entry,
            input,
            changed: Notify::new(),
        });
        let returned = {
            let chain = AssertUnwindSafe(session.clone().around_chain()).catch_unwind();
            tokio::pin!(chain);
            tokio::select! {
                biased;
                result = &mut chain => result,
                error = session.monitor() => { session.stop(error); chain.await }
            }
            .unwrap_or_else(|_| {
                let error = ToolRuntimeError::Execution {
                    detail: "execution stage panicked".into(),
                };
                session
                    .call
                    .execution_exception
                    .store(true, Ordering::Release);
                session.fail(error.clone());
                Err(error)
            })
        };
        session.record_dispatch(&returned);
        tokio::select! {
            biased;
            _ = session.drain() => {},
            error = session.monitor() => { session.stop(error); session.drain().await; }
        }
        let state = session.lock()?;
        if let Some(error) = &state.error {
            return Err(error.clone());
        }
        if let Some(denial) = &state.denial {
            return Ok(denial.clone());
        }
        returned
    }
}
