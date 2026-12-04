//! Effectful work stays owned until its actual callbacks and continuations end.
use super::*;
use crate::runtime::registry::{Entry, ExecutionSnapshot};
use cordis_plugin_sdk::{CallbackError, DispatchMode, EventNext, ListenerCall};
use tool_execution_contracts::{ToolDelegateEvent, ToolDelegation, ToolExecuteEvent, ToolExecuteRequest, ToolExecutionBinding};
use tokio::sync::Notify;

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
fn is_control_stop(error: &(dyn std::error::Error + 'static)) -> bool {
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
    entry: ToolExecutionBinding,
    stage: Stage,
    input: Arc<ToolExecutionInput>,
}
pub(crate) struct Session {
    engine: Arc<RuntimeEngine>,
    call: Arc<Call>,
    data: Arc<ToolPreparedData>,
    entry: Arc<Entry>,
    input: Arc<ToolPolicyInput>,
    snapshot: ExecutionSnapshot,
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
    around: Vec<ToolExecutionBinding>,
    delegates: Vec<ToolExecutionBinding>,
    terminal: bool,
    effects: Vec<EffectReceipt>,
}
struct EffectReceipt {
    entry: ToolExecutionBinding,
    stage: Stage,
    returned: watch::Receiver<Option<Result<ToolBodyOutput, ToolRuntimeError>>>,
}
impl State {
    fn closed(&self) -> bool {
        self.sealed || self.error.is_some() || self.stop.is_some() || self.denial.is_some()
    }
}
impl Session {
    fn lock(&self) -> Result<std::sync::MutexGuard<'_, State>, ToolRuntimeError> {
        self.state.lock().map_err(|_| ToolRuntimeError::Unavailable)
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
        if self
            .snapshot
            .entries
            .iter()
            .any(|entry| !entry.binding.is_active())
        {
            return Err(ToolRuntimeError::Unavailable);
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
    async fn actual_result(
        &self,
        entry: &ToolExecutionBinding,
        stage: Stage,
    ) -> Option<Result<ToolBodyOutput, ToolRuntimeError>> {
        let mut receiver = self
            .lock()
            .ok()?
            .effects
            .iter()
            .find(|effect| effect.stage == stage && effect.entry.same_instance(entry))?
            .returned
            .clone();
        loop {
            if let Some(result) = receiver.borrow_and_update().clone() {
                return Some(result);
            }
            if receiver.changed().await.is_err() {
                return Some(Err(ToolRuntimeError::Unavailable));
            }
        }
    }
    async fn effect<F>(
        self: &Arc<Self>,
        entry: ToolExecutionBinding,
        stage: Stage,
        factory: F,
    ) -> Result<ToolBodyOutput, EffectError>
    where
        F: FnOnce() -> ToolBodyFuture + Send + 'static,
    {
        let registration = self
            .snapshot
            .entries
            .iter()
            .find(|candidate| candidate.binding.same_instance(&entry))
            .ok_or(ToolRuntimeError::Unavailable)?
            .registration
            .clone();
        let permit = self.engine.host.reserve_execution(
            self.engine.generation.clone(),
            self.call.owner.clone(),
            registration,
        )?;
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
            state.effects.push(EffectReceipt {
                entry: entry.clone(),
                stage,
                returned: receiver.clone(),
            });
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
                _=entry.cancelled()=>{self.stop(ToolRuntimeError::Unavailable);return Err(EffectError::Stopped(ToolRuntimeError::Unavailable));},
                _=self.engine.cancellation.cancelled()=>{self.stop(ToolRuntimeError::Unavailable);return Err(EffectError::Stopped(ToolRuntimeError::Unavailable));},
            }
        }
    }
    fn request(
        self: &Arc<Self>,
        entry: &ToolExecutionBinding,
        stage: Stage,
    ) -> Result<ToolExecuteRequest, ToolRuntimeError> {
        let input = Arc::new(ToolExecutionInput::new(
            self.input.clone(),
            self.lock()?.deadline,
            self.call.feedback(&self.engine),
        ));
        let binding = Arc::new(RequestBinding {
            session: self.clone(),
            entry: entry.clone(),
            stage,
            input: input.clone(),
        });
        Ok(ToolExecuteRequest::new(input, binding))
    }
    fn decode(
        request: &ToolExecuteRequest,
        entry: &ToolExecutionBinding,
        stage: Stage,
    ) -> Result<Arc<RequestBinding>, CallbackError> {
        let binding = request
            .binding::<Arc<RequestBinding>>()
            .ok_or_else(|| CallbackError::new("missing execution binding"))?
            .clone();
        if !std::ptr::eq(request.input(), binding.input.as_ref())
            || !entry.same_instance(&binding.entry)
            || stage != binding.stage
            || !std::ptr::eq(request.input().input(), binding.session.input.as_ref())
        {
            binding.session.fail(ToolRuntimeError::InvalidPreparation);
            return Err(CallbackError::new("invalid execution binding"));
        }
        Ok(binding)
    }
    fn begin(
        self: &Arc<Self>,
        entry: &ToolExecutionBinding,
        stage: Stage,
        layer: &Arc<()>,
    ) -> Result<Active, ToolRuntimeError> {
        self.new_work()?;
        let mut state = self.lock()?;
        if state.closed()
            || state.terminal
            || state
                .layers
                .iter()
                .any(|previous| Arc::ptr_eq(previous, layer))
            || !entry.is_active()
            || !self
                .snapshot
                .entries
                .iter()
                .any(|live| live.binding.same_instance(entry))
            || (stage == Stage::Around && !entry.has_around())
            || (stage == Stage::Delegate && !entry.has_delegate())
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
    fn visit(&self, entry: &ToolExecutionBinding, stage: Stage) -> Result<(), ToolRuntimeError> {
        self.new_work()?;
        let mut state = self.lock()?;
        let seen = if stage == Stage::Around {
            &mut state.around
        } else {
            &mut state.delegates
        };
        if seen.iter().any(|previous| previous.same_instance(entry)) {
            drop(state);
            self.fail(ToolRuntimeError::Unavailable);
            return Err(ToolRuntimeError::Unavailable);
        }
        seen.push(entry.clone());
        Ok(())
    }
    fn was_visited(
        &self,
        entry: &ToolExecutionBinding,
        stage: Stage,
    ) -> Result<bool, ToolRuntimeError> {
        let state = self.lock()?;
        let seen = if stage == Stage::Around {
            &state.around
        } else {
            &state.delegates
        };
        Ok(seen.iter().any(|previous| previous.same_instance(entry)))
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
        entry: ToolExecutionBinding,
        request: ToolExecuteRequest,
        handler: ToolAroundHandler,
        next: EventNext<ToolExecuteEvent>,
    ) -> Result<ToolBodyOutput, CallbackError> {
        let bound = Self::decode(&request, &entry, Stage::Around)?;
        let session = bound.session.clone();
        session
            .visit(&entry, Stage::Around)
            .map_err(CallbackError::with_source)?;
        let working = session.clone();
        let owning_entry = entry.clone();
        session
            .effect(owning_entry, Stage::Around, move || {
                Box::pin(async move {
                    let session = working;
                    let frame = Arc::new(Frame {
                        closed: AtomicBool::new(false),
                        next: Mutex::new(Some(next)),
                    });
                    let _close = CloseFrame(frame.clone());
                    let current = request.input().deadline();
                    let input = bound.input.clone();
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
                        let request = match session.request(&entry, Stage::Around) {
                            Ok(request) => request,
                            Err(error) => return Box::pin(async move { Err(error) }),
                        };
                        // Native next starts owned work now, before the returned waiter can
                        // be dropped by an outer callback. Never spawn a second body here.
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
        entry: ToolExecutionBinding,
        request: ToolExecuteRequest,
        handler: ToolDelegateHandler,
    ) -> Result<Option<ToolBodyOutput>, CallbackError> {
        let bound = Self::decode(&request, &entry, Stage::Delegate)?;
        let session = &bound.session;
        session
            .visit(&entry, Stage::Delegate)
            .map_err(CallbackError::with_source)?;
        let route = std::panic::catch_unwind(AssertUnwindSafe(|| handler(bound.input.clone())))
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
                let result = session.effect(entry, Stage::Delegate, move || future).await;
                result.map(Some).map_err(EffectError::callback)
            }
        }
    }
    pub(crate) async fn intercept(
        entry: ToolExecutionBinding,
        stage: Stage,
        layer: Arc<()>,
        call: ListenerCall,
    ) -> Result<cordis_plugin_sdk::ListenerResult, CallbackError> {
        let request = call
            .args::<ToolExecuteRequest>()
            .ok_or_else(|| CallbackError::new("missing execution input"))?;
        let bound = Self::decode(request, &entry, stage)?;
        let session = bound.session.clone();
        let mut active = session
            .begin(&entry, stage, &layer)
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
    fn around_chain(self: Arc<Self>, index: usize) -> ToolBodyFuture {
        Box::pin(async move {
            self.new_work()?;
            let next = (index..self.snapshot.entries.len())
                .find(|index| self.snapshot.entries[*index].binding.has_around());
            let Some(index) = next else {
                return self.clone().dispatch().await;
            };
            let entry = self.snapshot.entries[index].binding.clone();
            let request = self.request(&entry, Stage::Around)?;
            let context = self
                .engine
                .context
                .with_event_namespace(entry.namespace())
                .map_err(|_| ToolRuntimeError::Unavailable)?;
            let selected = context
                .with_event_routing(entry.routing().clone())
                .events()
                .dispatch::<ToolExecuteEvent>(DispatchMode::Waterfall, request.clone())
                .map_err(|_| ToolRuntimeError::Unavailable)?;
            let tail = self.clone();
            let expected = entry.clone();
            let result = selected
                .waterfall(move |request| {
                    let tail = tail.clone();
                    let expected = expected.clone();
                    async move {
                        Self::decode(&request, &expected, Stage::Around)?;
                        if !tail
                            .was_visited(&expected, Stage::Around)
                            .map_err(CallbackError::with_source)?
                        {
                            tail.fail(ToolRuntimeError::Unavailable);
                            return Err(CallbackError::new("required around producer did not run"));
                        }
                        tail.around_chain(index + 1)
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
            let mut result = if !self.was_visited(&entry, Stage::Around)? {
                Err(ToolRuntimeError::Unavailable)
            } else {
                result
            };
            let stopping = self.lock()?.stop.is_some();
            if result.is_err()
                && stopping
                && let Some(actual) = self.actual_result(&entry, Stage::Around).await
            {
                result = actual;
            }
            self.record_dispatch(&result);
            result
        })
    }
    fn delegate_chain(
        self: Arc<Self>,
        index: usize,
    ) -> Pin<Box<dyn Future<Output = Result<ToolDelegation, ToolRuntimeError>> + Send>> {
        Box::pin(async move {
            self.new_work()?;
            let next = (index..self.snapshot.entries.len())
                .find(|index| self.snapshot.entries[*index].binding.has_delegate());
            let Some(index) = next else {
                return Ok(ToolDelegation::NotHandled);
            };
            let entry = self.snapshot.entries[index].binding.clone();
            let request = self.request(&entry, Stage::Delegate)?;
            let context = self
                .engine
                .context
                .with_event_namespace(entry.namespace())
                .map_err(|_| ToolRuntimeError::Unavailable)?;
            let selected = context
                .with_event_routing(entry.routing().clone())
                .events()
                .dispatch::<ToolDelegateEvent>(DispatchMode::Waterfall, request.clone())
                .map_err(|_| ToolRuntimeError::Unavailable)?;
            let tail = self.clone();
            let expected = entry.clone();
            let result = selected
                .waterfall(move |request| {
                    let tail = tail.clone();
                    let expected = expected.clone();
                    async move {
                        Self::decode(&request, &expected, Stage::Delegate)?;
                        if !tail
                            .was_visited(&expected, Stage::Delegate)
                            .map_err(CallbackError::with_source)?
                        {
                            tail.fail(ToolRuntimeError::Unavailable);
                            return Err(CallbackError::new("required delegate producer did not run"));
                        }
                        tail.delegate_chain(index + 1)
                            .await
                            .map_err(CallbackError::with_source)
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
            let mut result = if !self.was_visited(&entry, Stage::Delegate)? {
                Err(ToolRuntimeError::Unavailable)
            } else {
                result
            };
            let stopping = self.lock()?.stop.is_some();
            if result.is_err()
                && stopping
                && let Some(actual) = self.actual_result(&entry, Stage::Delegate).await
            {
                result = actual.map(ToolDelegation::Handled);
            }
            if result.is_err() && self.lock()?.stop.is_none() {
                self.fail(self.dispatch_error("delegate dispatch failed"));
            }
            result
        })
    }
    async fn dispatch(self: Arc<Self>) -> Result<ToolBodyOutput, ToolRuntimeError> {
        match self.clone().delegate_chain(0).await? {
            ToolDelegation::Handled(output) => {
                if !self.lock()?.terminal {
                    self.fail(ToolRuntimeError::Unavailable);
                    return Err(ToolRuntimeError::Unavailable);
                }
                Ok(output)
            }
            ToolDelegation::NotHandled => {
                let mut active = self.claim(true)?.expect("local owner");
                let mut request = self.call.fused.request().clone();
                request.deadline = self.lock()?.deadline;
                let context = ToolCallContext::new(request, self.call.context.access().clone())?;
                let data = ToolPreparedData::new(
                    self.call.call.clone(),
                    self.call.effective.get().expect("prepared").clone(),
                    context,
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
                result
            }
        }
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
        snapshot: ExecutionSnapshot,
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
                around: Vec::new(),
                delegates: Vec::new(),
                terminal: false,
                effects: Vec::new(),
            }),
            call,
            data,
            entry,
            input,
            snapshot,
            changed: Notify::new(),
        });
        let returned = {
            let chain = AssertUnwindSafe(session.clone().around_chain(0)).catch_unwind();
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
