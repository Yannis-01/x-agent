//! Public before-policy waterfall over the calling scope. Any listener may
//! restrict the decision; the Runtime joins every recorded verdict with the
//! monotonic `restrict` order Deny > Ask > Allow.
use cordis_plugin_sdk::EventRouting;
use cordis_plugin_sdk::{
    CallbackError, Context, DispatchMode, GenerationCancellation, ListenerCall, ListenerKind,
    ListenerResult,
};
use futures_util::FutureExt;
use std::{
    panic::AssertUnwindSafe,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::sync::Notify;
use tool_execution_contracts::*;
use tool_execution_contracts::{PreToolDecision, ToolPolicyInput, ToolRuntimeError};
use tool_execution_contracts::{ToolBeforeEvent, ToolBeforeRequest};

/// One invocation's monotonic decision record. Every actual listener layer
/// writes its verdict here before the value reaches an enclosing wrapper, so
/// a wrapper cannot erase a recorded Deny or Ask.
pub(crate) struct Assessment {
    approval: Option<core_runtime_services::recovery::ApprovalBridge>,
    input: Arc<ToolPolicyInput>,
    state: Mutex<AssessmentState>,
    completed: Notify,
    stopped: Notify,
}
#[derive(Default)]
struct AssessmentState {
    sealed: bool,
    cancelled: bool,
    restriction: Option<PreToolDecision>,
    active_layers: usize,
    evaluated: Vec<ToolPolicyId>,
    owners: Vec<GenerationCancellation>,
}
impl Assessment {
    fn check_request(&self, request: &ToolBeforeRequest) -> Result<(), CallbackError> {
        if !std::ptr::eq(request.input(), self.input.as_ref())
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
        request: &ToolBeforeRequest,
    ) -> Result<LayerCompletion, CallbackError> {
        self.check_request(request)?;
        let mut state = self
            .state
            .lock()
            .map_err(|_| CallbackError::new("before assessment unavailable"))?;
        if state.sealed {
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
    pub(crate) async fn evaluate(
        &self,
        request: &ToolBeforeRequest,
        id: &ToolPolicyId,
        evaluator: &ToolBeforeEvaluator,
        owner: &GenerationCancellation,
    ) -> Result<PreToolDecision, CallbackError> {
        self.check_request(request)?;
        let attempt =
            AssertUnwindSafe(async { evaluator(self.input.clone()).await }).catch_unwind();
        let result = tokio::select! {
            biased;
            _ = owner.cancelled() => Err(ToolRuntimeError::Unavailable),
            _ = self.cancelled() => Err(ToolRuntimeError::Unavailable),
            result = attempt => result.unwrap_or(Err(ToolRuntimeError::Unavailable)),
        };
        let decision = result.map_err(|_| CallbackError::new("before evaluator failed"))?;
        {
            let mut state = self
                .state
                .lock()
                .map_err(|_| CallbackError::new("before assessment unavailable"))?;
            if !state.evaluated.contains(id) {
                state.evaluated.push(id.clone());
            }
            state.owners.push(owner.clone());
        }
        Ok(decision)
    }
    /// Policies the definition requires but the waterfall never executed.
    pub(crate) fn missing_required(&self, required: &[ToolPolicyId]) -> Vec<ToolPolicyId> {
        let evaluated = self
            .state
            .lock()
            .map(|state| state.evaluated.clone())
            .unwrap_or_default();
        required
            .iter()
            .filter(|id| !evaluated.contains(id))
            .cloned()
            .collect()
    }
    pub(super) fn new(input: Arc<ToolPolicyInput>) -> Arc<Self> {
        Arc::new(Self {
            approval: core_runtime_services::recovery::approval_bridge(),
            input,
            state: Mutex::new(AssessmentState::default()),
            completed: Notify::new(),
            stopped: Notify::new(),
        })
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
                    if state.cancelled {
                        return Err(ToolRuntimeError::Unavailable);
                    }
                    return Ok(state.restriction.clone().unwrap_or(PreToolDecision::Allow));
                }
            }
            completed.await;
        }
    }
}
/// Records every actual layer result before it reaches an enclosing wrapper.
/// This uses the SDK's existing registration interceptor; it does not change
/// generic waterfall semantics.
pub(crate) async fn intercept_layer(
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
    let mut layer = assessment.begin_layer(&request)?;
    let attempt = AssertUnwindSafe(async {
        if kind == ListenerKind::Mapper {
            let mapped = call.run()?.resolve::<ToolBeforeRequest>().await?;
            assessment.check_request(&mapped)?;
            Ok(ListenerResult::value(mapped))
        } else {
            let decision = call.run()?.resolve::<PreToolDecision>().await?;
            assessment.restrict_layer(decision.clone())?;
            Ok(ListenerResult::value(decision))
        }
    })
    .catch_unwind();
    // Cordis can resume a suspended listener on its microtask executor.
    let attempt =
        core_runtime_services::recovery::with_approval_bridge(assessment.approval.clone(), attempt);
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
            state.active_layers = state.active_layers.saturating_sub(1);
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

/// A restrictive join: no listener's return can erase a Deny or Ask recorded
/// by another.
pub(crate) fn restrict(current: PreToolDecision, next: PreToolDecision) -> PreToolDecision {
    match (current, next) {
        (
            PreToolDecision::Deferred { reason: left },
            PreToolDecision::Deferred { reason: right },
        ) => PreToolDecision::Deferred {
            reason: if left == right {
                left
            } else {
                format!("{left}\n{right}")
            },
        },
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
        (decision @ PreToolDecision::Deferred { .. }, _)
        | (_, decision @ PreToolDecision::Deferred { .. }) => decision,
        (decision @ PreToolDecision::Ask { .. }, _)
        | (_, decision @ PreToolDecision::Ask { .. }) => decision,
        _ => PreToolDecision::Allow,
    }
}
/// One public waterfall over the calling scope. The terminal allows unless a
/// listener denied, asked, or failed; failure stays Unavailable because a
/// failed policy layer must not silently authorize a call.
pub(super) async fn evaluate(
    input: Arc<ToolPolicyInput>,
    runtime: &Context,
    cancellation_poll: Duration,
    required: &[ToolPolicyId],
) -> Result<
    (
        PreToolDecision,
        Vec<ToolPolicyId>,
        Vec<GenerationCancellation>,
    ),
    ToolRuntimeError,
> {
    let assessment = Assessment::new(input.clone());
    let _cancel_assessment = CancelAssessment(assessment.clone());
    let request = ToolBeforeRequest::new(input.clone(), assessment.clone());
    let selected = runtime
        .with_event_routing(EventRouting::Broadcast)
        .events()
        .dispatch::<ToolBeforeEvent>(DispatchMode::Waterfall, request)
        .map_err(|_| ToolRuntimeError::Unavailable)?;
    let dispatched = selected.waterfall(|_| async { Ok(PreToolDecision::Allow) });
    tokio::pin!(dispatched);
    let returned = tokio::select! {
        biased;
        _ = interrupted(&input, cancellation_poll) => { assessment.cancel(); None },
        result = &mut dispatched => Some(result),
    };
    let recorded = tokio::select! {
        biased;
        _ = interrupted(&input, cancellation_poll) => { assessment.cancel(); assessment.seal().await? },
        recorded = assessment.seal() => recorded?,
    };
    let missing = assessment.missing_required(required);
    let owners = assessment
        .state
        .lock()
        .map_err(|_| ToolRuntimeError::Unavailable)?
        .owners
        .clone();
    match returned {
        Some(Ok(returned)) => Ok((restrict(recorded, returned), missing, owners)),
        _ if matches!(recorded, PreToolDecision::Deny { .. }) => Ok((recorded, missing, owners)),
        _ => Err(ToolRuntimeError::Unavailable),
    }
}

async fn interrupted(input: &ToolPolicyInput, poll: Duration) {
    let mut tick = tokio::time::interval(poll);
    let deadline = tokio::time::sleep_until(tokio::time::Instant::from_std(input.deadline()));
    tokio::pin!(deadline);
    loop {
        if input.cancellation().is_cancelled() || std::time::Instant::now() >= input.deadline() {
            return;
        }
        tokio::select! { biased; _ = &mut deadline => return, _ = tick.tick() => {} }
    }
}
