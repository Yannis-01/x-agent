//! Per-invocation evaluator records cannot be weakened by waterfall wrappers.
use cordis_plugin_sdk::{
    CallbackError, Context, DispatchMode, GenerationCancellation, ListenerCall, ListenerKind,
    ListenerResult,
};
use core_contracts::*;
use tool_execution_contracts::*;
use tool_execution_contracts::{PreToolDecision, ToolBeforeEvaluator, ToolPolicyId, ToolPolicyInput, ToolRuntimeError};
use tool_execution_contracts::{ToolBeforeEvent, ToolBeforeRequest};
use futures_util::FutureExt;
use std::{
    panic::AssertUnwindSafe,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::sync::Notify;

pub(crate) struct Assessment {
    id: ToolPolicyId,
    input: Arc<ToolPolicyInput>,
    state: Mutex<AssessmentState>,
    completed: Notify,
    stopped: Notify,
}
#[derive(Default)]
struct AssessmentState {
    claimed: bool,
    sealed: bool,
    completed: bool,
    cancelled: bool,
    result: Option<Result<PreToolDecision, ToolRuntimeError>>,
    restriction: Option<PreToolDecision>,
    failed: bool,
    active_layers: usize,
}
impl Assessment {
    fn check_request(
        &self,
        id: &ToolPolicyId,
        request: &ToolBeforeRequest,
    ) -> Result<(), CallbackError> {
        if id != &self.id
            || !std::ptr::eq(request.input(), self.input.as_ref())
            || !request
                .binding::<Arc<Self>>()
                .is_some_and(|bound| std::ptr::eq(bound.as_ref(), self))
        {
            return Err(CallbackError::new("invalid before assessment binding"));
        }
        Ok(())
    }
    fn begin_layer(
        self: &Arc<Self>,
        id: &ToolPolicyId,
        request: &ToolBeforeRequest,
    ) -> Result<LayerCompletion, CallbackError> {
        self.check_request(id, request)?;
        let mut state = self
            .state
            .lock()
            .map_err(|_| CallbackError::new("before assessment unavailable"))?;
        if state.sealed {
            state.failed = true;
            return Err(CallbackError::new("before assessment is sealed"));
        }
        state.active_layers = state
            .active_layers
            .checked_add(1)
            .ok_or_else(|| CallbackError::new("too many active before layers"))?;
        Ok(LayerCompletion {
            assessment: self.clone(),
            succeeded: false,
        })
    }
    fn restrict_layer(&self, decision: PreToolDecision) -> Result<(), CallbackError> {
        let mut state = self
            .state
            .lock()
            .map_err(|_| CallbackError::new("before assessment unavailable"))?;
        let current = state.restriction.take().unwrap_or(PreToolDecision::Allow);
        state.restriction = Some(restrict(current, decision));
        Ok(())
    }
    pub(super) fn new(id: ToolPolicyId, input: Arc<ToolPolicyInput>) -> Arc<Self> {
        Arc::new(Self {
            id,
            input,
            state: Mutex::new(AssessmentState::default()),
            completed: Notify::new(),
            stopped: Notify::new(),
        })
    }
    pub(crate) async fn evaluate(
        &self,
        id: &ToolPolicyId,
        request: &ToolBeforeRequest,
        evaluator: &ToolBeforeEvaluator,
        owner: &GenerationCancellation,
    ) -> Result<PreToolDecision, CallbackError> {
        self.check_request(id, request)?;
        {
            let mut state = self
                .state
                .lock()
                .map_err(|_| CallbackError::new("before assessment unavailable"))?;
            if state.claimed || state.sealed {
                return Err(CallbackError::new("invalid or repeated before evaluation"));
            }
            state.claimed = true;
        }
        let _completion = AssessmentCompletion(self);
        let attempt =
            AssertUnwindSafe(async { evaluator(self.input.clone()).await }).catch_unwind();
        let result = tokio::select! {
            biased;
            _ = owner.cancelled() => Err(ToolRuntimeError::Unavailable),
            _ = self.cancelled() => Err(ToolRuntimeError::Unavailable),
            result = attempt => result.unwrap_or(Err(ToolRuntimeError::Unavailable)),
        };
        self.state
            .lock()
            .map_err(|_| CallbackError::new("before assessment unavailable"))?
            .result = Some(result.clone());
        result.map_err(|_| CallbackError::new("before evaluator failed"))
    }
    fn cancel(&self) {
        if let Ok(mut state) = self.state.lock() {
            state.sealed = true;
            state.cancelled = true;
        }
        self.stopped.notify_waiters();
    }
    async fn cancelled(&self) {
        loop {
            let stopped = self.stopped.notified();
            tokio::pin!(stopped);
            stopped.as_mut().enable();
            if self
                .state
                .lock()
                .map(|state| state.cancelled)
                .unwrap_or(true)
            {
                return;
            }
            stopped.await;
        }
    }
    pub(super) async fn seal(&self) -> Result<PreToolDecision, ToolRuntimeError> {
        loop {
            let completed = self.completed.notified();
            tokio::pin!(completed);
            completed.as_mut().enable();
            {
                let mut state = self
                    .state
                    .lock()
                    .map_err(|_| ToolRuntimeError::Unavailable)?;
                state.sealed = true;
                if state.active_layers == 0 {
                    if !state.claimed || !state.completed {
                        return Err(ToolRuntimeError::Unavailable);
                    }
                    let mut decision = state.restriction.clone().unwrap_or(PreToolDecision::Allow);
                    if let Some(Ok(recorded)) = &state.result {
                        decision = restrict(decision, recorded.clone());
                    }
                    if matches!(decision, PreToolDecision::Deny { .. }) {
                        return Ok(decision);
                    }
                    if state.failed || !matches!(state.result, Some(Ok(_))) {
                        return Err(ToolRuntimeError::Unavailable);
                    }
                    return Ok(decision);
                }
            }
            completed.await;
        }
    }
}
/// Records every actual layer result before it reaches an enclosing wrapper.
/// This uses the SDK's existing registration interceptor only in the private
/// before namespace; it does not change generic waterfall semantics.
pub(crate) async fn intercept_layer(
    id: ToolPolicyId,
    kind: ListenerKind,
    call: ListenerCall,
) -> Result<ListenerResult, CallbackError> {
    let request = call
        .args::<ToolBeforeRequest>()
        .ok_or_else(|| CallbackError::new("missing before request"))?
        .clone();
    let assessment = request
        .binding::<Arc<Assessment>>()
        .ok_or_else(|| CallbackError::new("missing before assessment"))?
        .clone();
    let mut layer = assessment.begin_layer(&id, &request)?;
    let attempt = AssertUnwindSafe(async {
        if kind == ListenerKind::Mapper {
            let mapped = call.run()?.resolve::<ToolBeforeRequest>().await?;
            assessment.check_request(&id, &mapped)?;
            Ok(ListenerResult::value(mapped))
        } else {
            let decision = call.run()?.resolve::<PreToolDecision>().await?;
            assessment.restrict_layer(decision.clone())?;
            Ok(ListenerResult::value(decision))
        }
    })
    .catch_unwind();
    let result = tokio::select! {
        biased;
        _ = assessment.cancelled() => Err(CallbackError::new("before assessment cancelled")),
        result = attempt => result.unwrap_or_else(|_| Err(CallbackError::new("before layer panicked"))),
    };
    layer.succeeded = result.is_ok();
    result
}
struct LayerCompletion {
    assessment: Arc<Assessment>,
    succeeded: bool,
}
impl Drop for LayerCompletion {
    fn drop(&mut self) {
        if let Ok(mut state) = self.assessment.state.lock() {
            state.failed |= !self.succeeded;
            if state.active_layers == 0 {
                state.failed = true;
            } else {
                state.active_layers -= 1;
            }
        }
        self.assessment.completed.notify_waiters();
    }
}
struct CancelAssessment(Arc<Assessment>);
impl Drop for CancelAssessment {
    fn drop(&mut self) {
        self.0.cancel();
    }
}
struct AssessmentCompletion<'a>(&'a Assessment);
impl Drop for AssessmentCompletion<'_> {
    fn drop(&mut self) {
        if let Ok(mut state) = self.0.state.lock() {
            if state.result.is_none() {
                state.result = Some(Err(ToolRuntimeError::Unavailable));
            }
            state.completed = true;
        }
        self.0.completed.notify_waiters();
    }
}

/// A restrictive join: neither a wrapper's return nor the private evaluator
/// record can erase a Deny or Ask recorded by the other.
pub(super) fn restrict(current: PreToolDecision, next: PreToolDecision) -> PreToolDecision {
    match (current, next) {
        (PreToolDecision::Ask { reason: left }, PreToolDecision::Ask { reason: right }) => {
            PreToolDecision::Ask {
                reason: if left == right {
                    left
                } else {
                    format!("{left}\n{right}")
                },
            }
        }
        (decision @ PreToolDecision::Deny { .. }, _)
        | (_, decision @ PreToolDecision::Deny { .. }) => decision,
        (decision @ PreToolDecision::Ask { .. }, _)
        | (_, decision @ PreToolDecision::Ask { .. }) => decision,
        _ => PreToolDecision::Allow,
    }
}
pub(super) async fn evaluate(
    entry: &super::registry::BeforeEntry,
    input: Arc<ToolPolicyInput>,
    runtime: &Context,
    cancellation_poll: Duration,
) -> Result<PreToolDecision, ToolRuntimeError> {
    if !entry.binding.is_active() {
        return Err(ToolRuntimeError::Unavailable);
    }
    let assessment = Assessment::new(entry.registration.id().clone(), input.clone());
    let _cancel_assessment = CancelAssessment(assessment.clone());
    let request = ToolBeforeRequest::new(input.clone(), assessment.clone());
    // Dispatch from the Runtime generation, never from the producer's staged
    // apply context. Uncommitted policy listeners must not authorize calls.
    let context = runtime
        .with_event_namespace(entry.binding.namespace())
        .map_err(|_| ToolRuntimeError::Unavailable)?;
    let selected = context
        .with_event_routing(entry.binding.routing().clone())
        .events()
        .dispatch::<ToolBeforeEvent>(DispatchMode::Waterfall, request.clone())
        .map_err(|_| ToolRuntimeError::Unavailable)?;
    let returned = {
        let dispatched = selected.waterfall(|_| async {
            Err(CallbackError::new("required evaluator did not run"))
        });
        tokio::pin!(dispatched);
        tokio::select! {
            biased;
            _ = interrupted(entry, &input, cancellation_poll) => { assessment.cancel(); None },
            result = &mut dispatched => Some(result),
        }
        // The native read-only controller future and its claims drop here.
    };
    let recorded = tokio::select! {
        biased;
        _ = interrupted(entry, &input, cancellation_poll) => { assessment.cancel(); assessment.seal().await? },
        recorded = assessment.seal() => recorded?,
    };
    match returned {
        Some(Ok(returned)) => Ok(restrict(recorded, returned)),
        _ if matches!(recorded, PreToolDecision::Deny { .. }) => Ok(recorded),
        _ => Err(ToolRuntimeError::Unavailable),
    }
}

async fn interrupted(
    entry: &super::registry::BeforeEntry,
    input: &ToolPolicyInput,
    poll: Duration,
) {
    let mut tick = tokio::time::interval(poll);
    let deadline = tokio::time::sleep_until(tokio::time::Instant::from_std(input.deadline()));
    tokio::pin!(deadline);
    loop {
        if input.cancellation().is_cancelled()
            || !entry.binding.is_active()
            || std::time::Instant::now() >= input.deadline()
        {
            return;
        }
        tokio::select! { biased; _ = entry.binding.cancelled() => return, _ = &mut deadline => return, _ = tick.tick() => {} }
    }
}
