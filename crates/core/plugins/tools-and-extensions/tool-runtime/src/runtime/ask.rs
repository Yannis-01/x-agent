//! Public single-claim Ask waterfall over the calling scope.
use cordis_plugin_sdk::EventRouting;
use cordis_plugin_sdk::{
    CallbackError, Context, DispatchMode, ListenerCall, ListenerKind, ListenerResult,
};
use futures_util::FutureExt;
use std::{
    panic::AssertUnwindSafe,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::sync::Notify;
use tool_execution_contracts::{AskResolution, ToolAskHandler, ToolAskInput, ToolAskRoute};
use tool_execution_contracts::{ToolAskEvent, ToolAskRequest};

pub(crate) struct Assessment {
    approval: Option<core_runtime_services::recovery::ApprovalBridge>,
    input: Arc<ToolAskInput>,
    state: Mutex<State>,
    changed: Notify,
    stopped: Notify,
}
#[derive(Default)]
struct State {
    sealed: bool,
    cancelled: bool,
    failed: bool,
    active: usize,
    started: Vec<Arc<()>>,
    visited: usize,
    claimed: bool,
    resolved: Option<AskResolution>,
    restriction: Option<AskResolution>,
}
impl State {
    // Once any actual layer refuses or fails, a different, not-yet-visited
    // handler must not start interaction, even through reflected dispatch.
    // An untouched assessment and neutral Allow prefixes remain open for Next.
    fn closed_to_new_work(&self) -> bool {
        self.sealed
            || self.claimed
            || self.failed
            || self
                .restriction
                .as_ref()
                .is_some_and(|resolution| !matches!(resolution, AskResolution::Allow))
    }
}
impl Assessment {
    fn check(&self, request: &ToolAskRequest) -> Result<(), CallbackError> {
        if !std::ptr::eq(request.input(), self.input.as_ref())
            || !request
                .binding::<Arc<Self>>()
                .is_some_and(|bound| std::ptr::eq(bound.as_ref(), self))
        {
            return Err(CallbackError::new("invalid Ask invocation binding"));
        }
        Ok(())
    }
    fn begin(
        self: &Arc<Self>,
        layer: &Arc<()>,
        request: &ToolAskRequest,
    ) -> Result<Completion, CallbackError> {
        self.check(request)?;
        let mut state = self
            .state
            .lock()
            .map_err(|_| CallbackError::new("Ask assessment unavailable"))?;
        if state.closed_to_new_work()
            || state
                .started
                .iter()
                .any(|previous| Arc::ptr_eq(previous, layer))
        {
            state.failed = true;
            return Err(CallbackError::new("Ask layer cannot start"));
        }
        state.active = state
            .active
            .checked_add(1)
            .ok_or_else(|| CallbackError::new("too many Ask layers"))?;
        state.started.push(layer.clone());
        Ok(Completion {
            assessment: self.clone(),
            succeeded: false,
        })
    }
    fn record(&self, resolution: AskResolution) -> Result<(), CallbackError> {
        let mut state = self
            .state
            .lock()
            .map_err(|_| CallbackError::new("Ask assessment unavailable"))?;
        let previous = state.restriction.take().unwrap_or(AskResolution::Allow);
        state.restriction = Some(restrict(previous, resolution));
        Ok(())
    }
    pub(crate) async fn handle(
        &self,
        request: &ToolAskRequest,
        handler: &ToolAskHandler,
    ) -> Result<Option<AskResolution>, CallbackError> {
        self.check(request)?;
        {
            let mut state = self
                .state
                .lock()
                .map_err(|_| CallbackError::new("Ask assessment unavailable"))?;
            if state.closed_to_new_work() {
                state.failed = true;
                return Err(CallbackError::new("Ask handler already visited or claimed"));
            }
            state.visited += 1;
        }
        // Selection is synchronous and side-effect-free by contract. Interaction
        // is exclusively in the Handle future, after this private claim.
        let route =
            handler(self.input.clone()).map_err(|_| CallbackError::new("Ask routing failed"))?;
        let ToolAskRoute::Handle(future) = route else {
            return Ok(None);
        };
        {
            let mut state = self
                .state
                .lock()
                .map_err(|_| CallbackError::new("Ask assessment unavailable"))?;
            // Routing may have run concurrent read-only work before returning
            // this future. Recheck the same monotone gate immediately at claim.
            if state.closed_to_new_work() {
                state.failed = true;
                return Err(CallbackError::new("Ask claim unavailable"));
            }
            state.claimed = true;
        }
        let result = future
            .await
            .map_err(|_| CallbackError::new("Ask handler failed"))?;
        self.state
            .lock()
            .map_err(|_| CallbackError::new("Ask assessment unavailable"))?
            .resolved = Some(result.clone());
        Ok(Some(result))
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
    async fn seal(&self) -> AskResolution {
        loop {
            let changed = self.changed.notified();
            tokio::pin!(changed);
            changed.as_mut().enable();
            {
                let Ok(mut state) = self.state.lock() else {
                    return AskResolution::Unavailable;
                };
                state.sealed = true;
                if state.active == 0 {
                    let restriction = state.restriction.clone().unwrap_or(AskResolution::Allow);
                    // A public listener may answer without claiming; its returned value is
                    // restricted below. Only a call nobody answered stays Unavailable.
                    let resolution = state.resolved.clone().unwrap_or(AskResolution::Allow);
                    let resolution = restrict(restriction, resolution);
                    if state.failed || state.cancelled {
                        return restrict(resolution, AskResolution::Unavailable);
                    }
                    return resolution;
                }
            }
            changed.await;
        }
    }
}
struct Completion {
    assessment: Arc<Assessment>,
    succeeded: bool,
}
impl Drop for Completion {
    fn drop(&mut self) {
        if let Ok(mut state) = self.assessment.state.lock() {
            state.failed |= !self.succeeded;
            if state.active == 0 {
                state.failed = true;
            } else {
                state.active -= 1;
            }
        }
        self.assessment.changed.notify_waiters();
    }
}
struct Cancel(Arc<Assessment>);
impl Drop for Cancel {
    fn drop(&mut self) {
        self.0.cancel();
    }
}

/// A refusal from any actual layer is sticky, including a claimed handler's
/// Unavailable. The unhandled chain tail never authorizes, but is not recorded
/// as a fictitious failed producer before a different handler can claim.
fn restrict(current: AskResolution, next: AskResolution) -> AskResolution {
    match (current, next) {
        (resolution @ AskResolution::Rejected { .. }, _)
        | (_, resolution @ AskResolution::Rejected { .. }) => resolution,
        (AskResolution::Cancelled, _) | (_, AskResolution::Cancelled) => AskResolution::Cancelled,
        (AskResolution::Unavailable, _) | (_, AskResolution::Unavailable) => {
            AskResolution::Unavailable
        }
        _ => AskResolution::Allow,
    }
}
pub(crate) async fn intercept_layer(
    layer: Arc<()>,
    kind: ListenerKind,
    call: ListenerCall,
) -> Result<ListenerResult, CallbackError> {
    let request = call
        .args::<ToolAskRequest>()
        .ok_or_else(|| CallbackError::new("missing Ask request"))?
        .clone();
    let assessment = request
        .binding::<Arc<Assessment>>()
        .ok_or_else(|| CallbackError::new("missing Ask assessment"))?
        .clone();
    let mut completion = assessment.begin(&layer, &request)?;
    let attempt = AssertUnwindSafe(async {
        if kind == ListenerKind::Mapper {
            let mapped = call.run()?.resolve::<ToolAskRequest>().await?;
            assessment.check(&mapped)?;
            Ok(ListenerResult::value(mapped))
        } else {
            let result = call.run()?.resolve::<AskResolution>().await?;
            assessment.record(result.clone())?;
            Ok(ListenerResult::value(result))
        }
    })
    .catch_unwind();
    // Cordis can resume a suspended listener on its microtask executor.
    let attempt =
        core_runtime_services::recovery::with_approval_bridge(assessment.approval.clone(), attempt);
    let result = tokio::select! { biased;
        _ = assessment.cancelled() => Err(CallbackError::new("Ask assessment cancelled")),
        result = attempt => result.unwrap_or_else(|_| Err(CallbackError::new("Ask listener panicked"))),
    };
    completion.succeeded = result.is_ok();
    result
}
pub(super) async fn evaluate(
    input: Arc<ToolAskInput>,
    runtime: &Context,
    poll: Duration,
) -> AskResolution {
    let assessment = Arc::new(Assessment {
        approval: core_runtime_services::recovery::approval_bridge(),
        input,
        state: Mutex::new(State::default()),
        changed: Notify::new(),
        stopped: Notify::new(),
    });
    let _cancel = Cancel(assessment.clone());
    let returned = {
        let request = ToolAskRequest::new(assessment.input.clone(), assessment.clone());
        let dispatched = match runtime
            .with_event_routing(EventRouting::Broadcast)
            .events()
            .dispatch::<ToolAskEvent>(DispatchMode::Waterfall, request)
        {
            Ok(selected) => selected.waterfall(|_| async { Ok(AskResolution::Unavailable) }),
            Err(_) => return AskResolution::Unavailable,
        };
        tokio::pin!(dispatched);
        tokio::select! { biased;
            _ = interrupted(&assessment, poll) => { assessment.cancel(); None },
            result = &mut dispatched => Some(result),
        }
    };
    let recorded = tokio::select! { biased;
        _ = interrupted(&assessment, poll) => { assessment.cancel(); assessment.seal().await },
        result = assessment.seal() => result,
    };
    match returned {
        Some(Ok(returned)) => restrict(recorded, returned),
        _ => restrict(recorded, AskResolution::Unavailable),
    }
}
async fn interrupted(assessment: &Assessment, poll: Duration) {
    let input = assessment.input.execution();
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
