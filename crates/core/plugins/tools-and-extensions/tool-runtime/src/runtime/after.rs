//! Actual governance effects are owned independently of native listener waits.
use super::{
    engine::{Call, RuntimeEngine},
    owner::{ExecutionPermit, HostInner, in_call_owner},
    registry::AfterSnapshot,
    schema::within_depth,
};
use cordis_plugin_sdk::{CallbackError, DispatchMode, EventRouting};
use core_contracts::*;
use futures_util::FutureExt;
use observability_service_contracts::{
    OperationErrorClass, OperationFact, OperationOutcome, RecordedAfterOutcome,
    RuntimeOperationStage,
};
use std::{
    future::Future,
    panic::AssertUnwindSafe,
    sync::{Arc, Mutex, Weak},
    time::{Duration, Instant},
};
use tokio::sync::{Notify, oneshot};
use tool_execution_contracts::{ToolAfterEvent, ToolAfterReceipt, ToolAfterRequest};
use tool_execution_contracts::{
    ToolAfterHandler, ToolAfterInput, ToolCancellationView, ToolOutputDraft, ToolPolicyId,
    ToolPolicyInput, ToolRawOutput, ToolResult, ToolRuntimeError,
};

struct EffectOwner(Option<ExecutionPermit>);
impl Drop for EffectOwner {
    fn drop(&mut self) {
        if let Some(permit) = self.0.take() {
            permit.complete();
        }
    }
}
pub(crate) struct Assessment {
    input: Arc<ToolAfterInput>,
    host: Arc<HostInner>,
    call_owner: Arc<()>,
    effects: Weak<EffectOwner>,
    stop: CancellationToken,
    required: Vec<ToolPolicyId>,
    state: Mutex<State>,
    changed: Notify,
}
#[derive(Default)]
struct State {
    closing: bool,
    failed: bool,
    required_failed: bool,
    active: usize,
    candidate: Option<Arc<ToolOutputDraft>>,
}
impl State {
    fn new(candidate: Arc<ToolOutputDraft>) -> Self {
        Self {
            candidate: Some(candidate),
            ..Default::default()
        }
    }
}
struct Receipt {
    assessment: Weak<Assessment>,
    candidate: Arc<ToolOutputDraft>,
}
impl Assessment {
    fn check(&self, request: &ToolAfterRequest) -> Result<(), CallbackError> {
        if !std::ptr::eq(request.input(), self.input.as_ref())
            || !request
                .binding::<Arc<Self>>()
                .is_some_and(|a| std::ptr::eq(a.as_ref(), self))
        {
            self.fail();
            return Err(CallbackError::new("invalid output governance binding"));
        }
        Ok(())
    }
    fn required_failed(&self) -> bool {
        self.state.lock().is_ok_and(|state| state.required_failed)
    }
    fn mark_required_failure(&self, policy_id: &ToolPolicyId) {
        if self.required.iter().any(|id| id == policy_id)
            && let Ok(mut state) = self.state.lock()
        {
            state.required_failed = true;
        }
    }
    fn fail(&self) {
        if let Ok(mut state) = self.state.lock() {
            state.failed = true;
            state.closing = true;
        }
        self.stop.cancel();
        self.changed.notify_waiters();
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
            if self.stop.is_cancelled() || Instant::now() >= self.input.governance_deadline() {
                return;
            }
            tokio::select! { biased; _=tick.tick()=>{} }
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
        request: ToolAfterRequest,
        policy_id: ToolPolicyId,
        handler: ToolAfterHandler,
        downstream: Arc<ToolOutputDraft>,
    ) -> Result<ToolAfterReceipt, CallbackError> {
        let a = request
            .binding::<Arc<Self>>()
            .ok_or_else(|| CallbackError::new("missing output governance assessment"))?
            .clone();
        a.check(&request)?;
        {
            let state = a
                .state
                .lock()
                .map_err(|_| CallbackError::new("output governance unavailable"))?;
            if state.closing || state.failed {
                drop(state);
                a.fail();
                return Err(CallbackError::new("output governance producer closed"));
            }
        }
        let running = a.clone();
        a.owned(async move {
            let draft = match handler(running.input.clone(), downstream.as_ref().clone()).await {
                Ok(draft) => draft,
                Err(_) => {
                    running.mark_required_failure(&policy_id);
                    return Err(CallbackError::new("output governance producer failed"));
                }
            };
            if !valid_draft(&draft, &running.host) {
                return Err(CallbackError::new(
                    "output governance candidate exceeds the configured JSON depth",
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
    async fn seal(&self) -> Result<Sealed, ToolRuntimeError> {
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
                if state.active == 0 {
                    return Ok(Sealed {
                        candidate: state.candidate.clone(),
                        required_failed: state.required_failed,
                    });
                }
            }
            tokio::select! { biased; ()=self.interrupted()=>{self.fail();return Err(ToolRuntimeError::Unavailable);}, _=changed=>{} }
        }
    }
}
struct Sealed {
    candidate: Option<Arc<ToolOutputDraft>>,
    required_failed: bool,
}
fn valid_draft(draft: &ToolOutputDraft, host: &HostInner) -> bool {
    // Size is not bounded here: the concrete tool owns its result ceiling.
    // Depth still is, because the recursive walk must terminate safely.
    draft
        .result
        .structured
        .iter()
        .chain(draft.context.iter())
        .all(|value| within_depth(value, host.limits.max_json_depth.get()))
}
async fn evaluate(
    engine: &RuntimeEngine,
    call: &Arc<Call>,
    execution: Arc<ToolPolicyInput>,
    raw: ToolRawOutput,
    previous: Arc<ToolResult>,
    required: &[ToolPolicyId],
) -> Result<Sealed, ToolRuntimeError> {
    let deadline = engine
        .host
        .limits
        .governance_timeout
        .and_then(|timeout| Instant::now().checked_add(timeout))
        .unwrap_or_else(|| Instant::now() + Duration::from_secs(86400 * 365));
    let stop = CancellationToken::new();
    let original = Arc::new(ToolOutputDraft::new(previous.as_ref().clone()));
    let input = Arc::new(ToolAfterInput::new(
        execution,
        raw,
        previous,
        ToolCancellationView::new(stop.clone()),
        deadline,
        call.feedback(engine),
        call.execution_duration_ms(),
    ));
    let effects = Arc::new(EffectOwner(Some(
        engine
            .host
            .reserve_callback(engine.generation.clone(), call.owner.clone())?,
    )));
    let a = Arc::new(Assessment {
        input: input.clone(),
        host: engine.host.clone(),
        call_owner: call.owner.clone(),
        effects: Arc::downgrade(&effects),
        stop,
        required: required.to_vec(),
        state: Mutex::new(State::new(original.clone())),
        changed: Notify::new(),
    });
    let request = ToolAfterRequest::new(input, a.clone());
    let selected = engine
        .context
        .with_event_routing(EventRouting::Broadcast)
        .events()
        .dispatch::<ToolAfterEvent>(DispatchMode::Waterfall, request)
        .map_err(|_| ToolRuntimeError::Unavailable)?;
    let terminal = a.clone();
    let dispatched = selected.waterfall(move |_| {
        let terminal = terminal.clone();
        async move {
            let candidate = terminal
                .state
                .lock()
                .ok()
                .and_then(|s| s.candidate.clone())
                .ok_or_else(|| CallbackError::new("output governance unavailable"))?;
            Ok(ToolAfterReceipt::new(
                candidate.clone(),
                Receipt {
                    assessment: Arc::downgrade(&terminal),
                    candidate,
                },
            ))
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
    let mut sealed = a.seal().await.unwrap_or(Sealed {
        candidate: None,
        required_failed: false,
    });
    // Prevent any later reflected claim or candidate after this step settles.
    sealed.required_failed |= a.required_failed();
    drop(effects);
    Ok(sealed)
}
pub(super) async fn govern(
    engine: &RuntimeEngine,
    call: &Arc<Call>,
    snapshot: &AfterSnapshot,
    input: Arc<ToolPolicyInput>,
    raw: ToolRawOutput,
    result: ToolResult,
) -> Result<ToolResult, ToolRuntimeError> {
    let observation = call.diagnostics.child(RuntimeOperationStage::After);
    let original = Arc::new(result);
    let outcome = evaluate(
        engine,
        call,
        input,
        raw,
        original.clone(),
        &snapshot.required,
    )
    .await;
    let failed_outcome = outcome
        .as_ref()
        .err()
        .map(super::diagnostics::error_outcome)
        .unwrap_or(OperationOutcome::Error(OperationErrorClass::Execution));
    match outcome {
        Ok(sealed) if sealed.required_failed => {
            observation.fact(OperationFact::After(RecordedAfterOutcome::RequiredFailed));
            observation.outcome(failed_outcome);
            Err(ToolRuntimeError::Execution {
                detail: "required output governance did not complete".into(),
            })
        }
        Ok(sealed) => match sealed.candidate {
            Some(draft) if call.context_data.append(draft.context.clone()).is_ok() => {
                observation.fact(OperationFact::After(RecordedAfterOutcome::Applied));
                observation.outcome(OperationOutcome::Success);
                Ok(draft.result.clone())
            }
            _ => {
                observation.fact(OperationFact::After(RecordedAfterOutcome::OptionalFallback));
                observation.outcome(failed_outcome);
                Ok(original.as_ref().clone())
            }
        },
        Err(error) => {
            observation.fact(OperationFact::After(RecordedAfterOutcome::RequiredFailed));
            observation.outcome(failed_outcome);
            Err(error)
        }
    }
}
