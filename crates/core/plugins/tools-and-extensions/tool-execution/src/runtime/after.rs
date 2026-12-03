//! Actual governance effects are owned independently of native listener waits.
use super::{
    engine::{Call, RuntimeEngine},
    owner::{ExecutionPermit, HostInner, in_call_owner},
    registry::{AfterEntry, AfterSnapshot},
    schema::within_limits,
};
use cordis_plugin_sdk::{CallbackError, DispatchMode, ListenerCall, ListenerResult};
use core_contracts::*;
use tool_execution_contracts::*;
use observability_service_contracts::{OperationErrorClass, OperationFact, OperationOutcome, RecordedAfterOutcome, RuntimeOperationStage};
use tool_execution_contracts::{ToolAfterHandler, ToolAfterInput, ToolCancellationView, ToolOutputDraft, ToolPolicyInput, ToolRawOutput, ToolResult, ToolRuntimeError};
use tool_execution_contracts::{ToolAfterBinding, ToolAfterEvent, ToolAfterReceipt, ToolAfterRequest};
use futures_util::FutureExt;
use std::{
    future::Future,
    panic::AssertUnwindSafe,
    sync::{Arc, Mutex, Weak},
    time::Instant,
};
use tokio::sync::{Notify, oneshot};

struct EffectOwner(Option<ExecutionPermit>);
impl Drop for EffectOwner {
    fn drop(&mut self) {
        if let Some(permit) = self.0.take() {
            permit.complete();
        }
    }
}
pub(crate) struct Assessment {
    entry: Arc<AfterEntry>,
    input: Arc<ToolAfterInput>,
    host: Arc<HostInner>,
    call_owner: Arc<()>,
    effects: Weak<EffectOwner>,
    stop: CancellationToken,
    state: Mutex<State>,
    changed: Notify,
}
#[derive(Default)]
struct State {
    closing: bool,
    failed: bool,
    claimed: bool,
    completed: bool,
    active: usize,
    layers: Vec<Arc<()>>,
    candidate: Option<Arc<ToolOutputDraft>>,
}
struct Receipt {
    assessment: Weak<Assessment>,
    candidate: Arc<ToolOutputDraft>,
}
impl Assessment {
    fn check(
        &self,
        binding: &ToolAfterBinding,
        request: &ToolAfterRequest,
    ) -> Result<(), CallbackError> {
        if !binding.same_instance(&self.entry.binding)
            || !std::ptr::eq(request.input(), self.input.as_ref())
            || !request
                .binding::<Arc<Self>>()
                .is_some_and(|a| std::ptr::eq(a.as_ref(), self))
        {
            self.fail();
            return Err(CallbackError::new("invalid output governance binding"));
        }
        Ok(())
    }
    fn fail(&self) {
        if let Ok(mut state) = self.state.lock() {
            state.failed = true;
            state.closing = true;
            state.candidate = None;
        }
        self.stop.cancel();
        self.changed.notify_waiters();
    }
    fn begin(
        self: &Arc<Self>,
        binding: &ToolAfterBinding,
        request: &ToolAfterRequest,
        layer: &Arc<()>,
    ) -> Result<Layer, CallbackError> {
        self.check(binding, request)?;
        let actor = self
            .effects
            .upgrade()
            .ok_or_else(|| CallbackError::new("output governance owner completed"))?;
        let mut state = self
            .state
            .lock()
            .map_err(|_| CallbackError::new("output governance unavailable"))?;
        if state.closing
            || state.failed
            || !binding.is_active()
            || !binding.producer().is_ready()
            || state.layers.iter().any(|old| Arc::ptr_eq(old, layer))
        {
            drop(state);
            self.fail();
            return Err(CallbackError::new(
                "output governance layer closed or repeated",
            ));
        }
        state.active = state
            .active
            .checked_add(1)
            .ok_or_else(|| CallbackError::new("output governance capacity exhausted"))?;
        state.layers.push(layer.clone());
        Ok(Layer {
            assessment: self.clone(),
            _owner: actor,
        })
    }
    /// The returned receiver is only a control wait. The actual future, captures
    /// and finite permit survive dropping it, owner retirement and timeout.
    async fn owned<F, T>(self: &Arc<Self>, future: F) -> Result<T, CallbackError>
    where
        F: Future<Output = Result<T, CallbackError>> + Send + 'static,
        T: Send + 'static,
    {
        let owner = self.effects.upgrade().ok_or_else(|| {
            self.fail();
            CallbackError::new("output governance owner completed")
        })?;
        let (sender, receiver) = oneshot::channel();
        let worker = self.host.executor.spawn(in_call_owner(
            Arc::downgrade(&self.host),
            self.call_owner.clone(),
            AssertUnwindSafe(future).catch_unwind(),
        ));
        let assessment = self.clone();
        self.host.executor.spawn(in_call_owner(
            Arc::downgrade(&self.host),
            self.call_owner.clone(),
            async move {
                let result = match worker.await {
                    Ok(Ok(result)) => result,
                    _ => Err(CallbackError::new(
                        "output governance callback stopped or panicked",
                    )),
                };
                if result.is_err() {
                    assessment.fail();
                }
                // Only the actual join permits reuse of the effect and call slots.
                drop(owner);
                let _ = sender.send(result);
            },
        ));
        tokio::select! {
            biased;
            result = receiver => result.unwrap_or_else(|_| { self.fail(); Err(CallbackError::new("output governance result unavailable")) }),
            () = self.interrupted() => { self.fail(); Err(CallbackError::new("output governance wait ended")) },
        }
    }
    async fn interrupted(&self) {
        let mut tick = tokio::time::interval(self.host.limits.cancellation_poll);
        loop {
            if self.stop.is_cancelled()
                || !self.entry.binding.is_active()
                || Instant::now() >= self.input.governance_deadline()
            {
                return;
            }
            tokio::select! { biased; ()=self.entry.binding.cancelled()=>return, _=tick.tick()=>{} }
        }
    }
    fn valid(&self, receipt: &ToolAfterReceipt) -> bool {
        let Some(binding) = receipt.binding::<Arc<Receipt>>() else {
            return false;
        };
        binding
            .assessment
            .upgrade()
            .is_some_and(|a| std::ptr::eq(a.as_ref(), self))
            && std::ptr::eq(receipt.value(), binding.candidate.as_ref())
            && self.state.lock().is_ok_and(|s| {
                !s.failed
                    && s.candidate
                        .as_ref()
                        .is_some_and(|v| Arc::ptr_eq(v, &binding.candidate))
            })
    }
    pub(crate) async fn produce(
        binding: ToolAfterBinding,
        request: ToolAfterRequest,
        handler: ToolAfterHandler,
    ) -> Result<ToolAfterReceipt, CallbackError> {
        let a = request
            .binding::<Arc<Self>>()
            .ok_or_else(|| CallbackError::new("missing output governance assessment"))?
            .clone();
        a.check(&binding, &request)?;
        {
            let mut state = a
                .state
                .lock()
                .map_err(|_| CallbackError::new("output governance unavailable"))?;
            if state.closing || state.failed || state.claimed || !binding.is_active() {
                drop(state);
                a.fail();
                return Err(CallbackError::new(
                    "output governance producer closed or claimed",
                ));
            }
            state.claimed = true;
        }
        let completed = Producer {
            assessment: a.clone(),
            _owner: a
                .effects
                .upgrade()
                .ok_or_else(|| CallbackError::new("output governance owner completed"))?,
        };
        let running = a.clone();
        a.owned(async move {
            let _completed = completed;
            if !running.entry.binding.is_active() || !running.entry.binding.producer().is_ready() {
                return Err(CallbackError::new("output governance owner not ready"));
            }
            let draft = handler(running.input.clone())
                .await
                .map_err(|_| CallbackError::new("output governance producer failed"))?;
            if !valid_draft(&draft, &running.host) {
                return Err(CallbackError::new(
                    "output governance candidate exceeds limits",
                ));
            }
            let candidate = Arc::new(draft);
            {
                let mut state = running
                    .state
                    .lock()
                    .map_err(|_| CallbackError::new("output governance unavailable"))?;
                if state.failed
                    || running.stop.is_cancelled()
                    || !running.entry.binding.is_active()
                    || Instant::now() >= running.input.governance_deadline()
                {
                    return Err(CallbackError::new("late output governance candidate"));
                }
                state.candidate = Some(candidate.clone());
            }
            let receipt = Arc::new(Receipt {
                assessment: Arc::downgrade(&running),
                candidate: candidate.clone(),
            });
            Ok(ToolAfterReceipt::new(candidate, receipt))
        })
        .await
    }
    pub(crate) async fn intercept(
        binding: ToolAfterBinding,
        layer: Arc<()>,
        call: ListenerCall,
    ) -> Result<ListenerResult, CallbackError> {
        let request = call
            .args::<ToolAfterRequest>()
            .ok_or_else(|| CallbackError::new("missing output governance request"))?;
        let a = request
            .binding::<Arc<Self>>()
            .ok_or_else(|| CallbackError::new("missing output governance assessment"))?
            .clone();
        let active = a.begin(&binding, request, &layer)?;
        let _active = active;
        // Native call frames are task-local in e618. Transport wrappers stay
        // on that frame; only the typed governance producer may perform effects
        // and owns those independently below. Control-frame cancellation drops
        // no actual typed governance future.
        let returned = AssertUnwindSafe(async { call.run()?.resolve::<ToolAfterReceipt>().await })
            .catch_unwind()
            .await;
        match returned {
            Ok(Ok(receipt)) if a.valid(&receipt) => Ok(ListenerResult::value(receipt)),
            _ => {
                a.fail();
                Err(CallbackError::new(
                    "output governance transport failed or returned a foreign receipt",
                ))
            }
        }
    }

    async fn seal(&self) -> Result<Arc<ToolOutputDraft>, ToolRuntimeError> {
        loop {
            let changed = self.changed.notified();
            tokio::pin!(changed);
            changed.as_mut().enable();
            {
                let mut state = self
                    .state
                    .lock()
                    .map_err(|_| ToolRuntimeError::Unavailable)?;
                state.closing = true;
                if state.failed {
                    return Err(ToolRuntimeError::Unavailable);
                }
                if state.active == 0 && (!state.claimed || state.completed) {
                    return state.candidate.clone().ok_or(ToolRuntimeError::Unavailable);
                }
            }
            tokio::select! { biased; ()=self.interrupted()=>{self.fail();return Err(ToolRuntimeError::Unavailable);}, _=changed=>{} }
        }
    }
}
struct Layer {
    assessment: Arc<Assessment>,
    _owner: Arc<EffectOwner>,
}
impl Drop for Layer {
    fn drop(&mut self) {
        if let Ok(mut s) = self.assessment.state.lock() {
            s.active = s.active.saturating_sub(1);
        }
        self.assessment.changed.notify_waiters();
    }
}
struct Producer {
    assessment: Arc<Assessment>,
    _owner: Arc<EffectOwner>,
}
impl Drop for Producer {
    fn drop(&mut self) {
        if let Ok(mut s) = self.assessment.state.lock() {
            s.completed = true;
        }
        self.assessment.changed.notify_waiters();
    }
}
fn valid_draft(draft: &ToolOutputDraft, host: &HostInner) -> bool {
    let limits = &host.limits;
    let mut bytes = draft.result.content.len();
    if bytes > limits.max_after_value_bytes.get()
        || draft.context.len() > limits.max_context_entries.get()
    {
        return false;
    }
    for value in draft.result.structured.iter().chain(draft.context.iter()) {
        if !within_limits(
            value,
            limits.max_after_value_bytes.get(),
            limits.max_json_depth.get(),
        ) {
            return false;
        }
        let Ok(encoded) = serde_json::to_vec(value) else {
            return false;
        };
        let Some(total) = bytes
            .checked_add(encoded.len())
            .filter(|n| *n <= limits.max_after_value_bytes.get())
        else {
            return false;
        };
        bytes = total;
    }
    true
}
async fn evaluate(
    engine: &RuntimeEngine,
    call: &Arc<Call>,
    entry: &Arc<AfterEntry>,
    execution: Arc<ToolPolicyInput>,
    raw: ToolRawOutput,
    previous: Arc<ToolResult>,
) -> Result<Arc<ToolOutputDraft>, ToolRuntimeError> {
    if !entry.binding.is_active() || !entry.binding.producer().is_published(&engine.context) {
        return Err(ToolRuntimeError::Unavailable);
    }
    let deadline = Instant::now()
        .checked_add(engine.host.limits.governance_timeout)
        .ok_or(ToolRuntimeError::Unavailable)?;
    let stop = CancellationToken::new();
    let input = Arc::new(ToolAfterInput::new(
        execution,
        raw,
        previous,
        ToolCancellationView::new(stop.clone()),
        deadline,
        call.feedback(engine),
    ));
    let effects = Arc::new(EffectOwner(Some(engine.host.reserve_after(
        engine.generation.clone(),
        call.owner.clone(),
        entry.registration.clone(),
    )?)));
    let a = Arc::new(Assessment {
        entry: entry.clone(),
        input: input.clone(),
        host: engine.host.clone(),
        call_owner: call.owner.clone(),
        effects: Arc::downgrade(&effects),
        stop,
        state: Mutex::new(State::default()),
        changed: Notify::new(),
    });
    let request = ToolAfterRequest::new(input, a.clone());
    let context = engine
        .context
        .with_event_namespace(entry.binding.namespace())
        .map_err(|_| ToolRuntimeError::Unavailable)?;
    let selected = context
        .with_event_routing(entry.binding.routing().clone())
        .events()
        .dispatch::<ToolAfterEvent>(DispatchMode::Waterfall, request.clone())
        .map_err(|_| ToolRuntimeError::Unavailable)?;
    let producer = entry.binding.producer();
    let producer_context = engine
        .context
        .with_event_namespace(producer.namespace())
        .map_err(|_| ToolRuntimeError::Unavailable)?;
    let selected_producer = producer_context
        .with_event_routing(producer.routing())
        .events()
        .dispatch::<ToolAfterEvent>(DispatchMode::Waterfall, request.clone())
        .map_err(|_| ToolRuntimeError::Unavailable)?;
    let producer = Mutex::new(Some(selected_producer));
    let dispatched = selected.waterfall(move |request| {
        let producer = producer.lock().ok().and_then(|mut slot| slot.take());
        async move {
            let Some(producer) = producer else {
                return Err(CallbackError::new("registered governance producer absent"));
            };
            producer
                .waterfall(|_| async {
                    Err(CallbackError::new("registered governance producer absent"))
                })
                .await
                .map_err(CallbackError::with_source)
        }
    });
    tokio::pin!(dispatched);
    let returned = tokio::select! {
        biased;
        ()=a.interrupted()=>{a.fail();None},
        result=&mut dispatched=>Some(result),
    };
    if !matches!(returned, Some(Ok(ref receipt)) if a.valid(receipt)) {
        a.fail();
    }
    let result = a.seal().await;
    // Prevent any later reflected claim or candidate after this step settles.
    if result.is_err() {
        a.fail();
    }
    drop(effects);
    result
}
pub(super) async fn govern(
    engine: &RuntimeEngine,
    call: &Arc<Call>,
    snapshot: &AfterSnapshot,
    input: Arc<ToolPolicyInput>,
    raw: ToolRawOutput,
    result: ToolResult,
) -> Result<ToolResult, ToolRuntimeError> {
    let mut previous = Arc::new(result);
    for entry in &snapshot.entries {
        let observation = call.diagnostics.child(RuntimeOperationStage::After);
        let result = evaluate(
            engine,
            call,
            entry,
            input.clone(),
            raw.clone(),
            previous.clone(),
        )
        .await;
        let failed_outcome = result
            .as_ref()
            .err()
            .map(super::diagnostics::error_outcome)
            .unwrap_or(OperationOutcome::Error(OperationErrorClass::Execution));
        match result {
            Ok(draft) if call.context_data.append(draft.context.clone()).is_ok() => {
                observation.fact(OperationFact::After(RecordedAfterOutcome::Applied));
                observation.outcome(OperationOutcome::Success);
                previous = Arc::new(draft.result.clone())
            }
            _ if snapshot.required.contains(entry.registration.id()) => {
                observation.fact(OperationFact::After(RecordedAfterOutcome::RequiredFailed));
                observation.outcome(failed_outcome);
                return Err(ToolRuntimeError::Execution {
                    detail: "required output governance did not complete".into(),
                });
            }
            _ => {
                observation.fact(OperationFact::After(RecordedAfterOutcome::OptionalFallback));
                observation.outcome(failed_outcome);
            } // Optional fallback is observed at its actual branch, never guessed from Completed.
        }
    }
    Ok(previous.as_ref().clone())
}
