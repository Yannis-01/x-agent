//! One whole-value producer per bound Cordis step. Transport wrappers
//! cannot erase its recorded value or propose a replacement through an ack.
use super::{registry::RewriteEntry, schema::within_limits};
use cordis_plugin_sdk::{CallbackError, Context, DispatchMode, ListenerCall, ListenerResult};
use core_contracts::*;
use tool_execution_contracts::*;
use tool_execution_contracts::{ToolInputRewriteInput, ToolInputRewriter, ToolRuntimeError};
use tool_execution_contracts::{ToolInputRewriteBinding, ToolInputRewriteEvent, ToolInputRewriteReceipt, ToolInputRewriteRequest};
use futures_util::FutureExt;
use serde_json::Value;
use std::{
    panic::AssertUnwindSafe,
    sync::{Arc, Mutex, Weak},
    time::{Duration, Instant},
};
use tokio::sync::Notify;

pub(crate) struct Assessment {
    binding: ToolInputRewriteBinding,
    input: Arc<ToolInputRewriteInput>,
    max_bytes: usize,
    max_depth: usize,
    max_error_bytes: usize,
    state: Mutex<State>,
    changed: Notify,
    stopped: Notify,
}
#[derive(Default)]
struct State {
    closing: bool,
    cancelled: bool,
    claimed: bool,
    completed: bool,
    layers: Vec<Arc<()>>,
    active: usize,
    candidate: Option<Arc<Value>>,
    failed: Option<ToolRuntimeError>,
}
struct ReceiptBinding {
    assessment: Weak<Assessment>,
    value: Arc<Value>,
}
impl Assessment {
    fn check(
        &self,
        entry: &ToolInputRewriteBinding,
        request: &ToolInputRewriteRequest,
    ) -> Result<(), CallbackError> {
        if !entry.same_instance(&self.binding)
            || !std::ptr::eq(request.input(), self.input.as_ref())
            || !request
                .binding::<Arc<Self>>()
                .is_some_and(|bound| std::ptr::eq(bound.as_ref(), self))
        {
            return Err(CallbackError::new("invalid input rewrite binding"));
        }
        Ok(())
    }
    fn begin(
        self: &Arc<Self>,
        entry: &ToolInputRewriteBinding,
        request: &ToolInputRewriteRequest,
        layer: &Arc<()>,
    ) -> Result<Layer, CallbackError> {
        self.check(entry, request)?;
        let mut state = self
            .state
            .lock()
            .map_err(|_| CallbackError::new("input rewrite state unavailable"))?;
        if state.closing
            || !entry.is_active()
            || state.layers.iter().any(|old| Arc::ptr_eq(old, layer))
        {
            drop(state);
            self.fail(ToolRuntimeError::Unavailable);
            return Err(CallbackError::new(
                "input rewrite layer is closed or repeated",
            ));
        }
        state.active = state
            .active
            .checked_add(1)
            .ok_or_else(|| CallbackError::new("input rewrite layer capacity exhausted"))?;
        state.layers.push(layer.clone());
        Ok(Layer(self.clone()))
    }
    pub(crate) async fn produce(
        entry: ToolInputRewriteBinding,
        request: ToolInputRewriteRequest,
        rewriter: ToolInputRewriter,
    ) -> Result<ToolInputRewriteReceipt, CallbackError> {
        let assessment = request
            .binding::<Arc<Self>>()
            .ok_or_else(|| CallbackError::new("missing input rewrite assessment"))?
            .clone();
        assessment.check(&entry, &request)?;
        {
            let mut state = assessment
                .state
                .lock()
                .map_err(|_| CallbackError::new("input rewrite state unavailable"))?;
            if state.closing || state.claimed || !entry.is_active() {
                return Err(CallbackError::new(
                    "input rewriter is closed or already claimed",
                ));
            }
            state.claimed = true;
        }
        let _completed = ProducerCompletion(&assessment);
        let attempt =
            AssertUnwindSafe(async { rewriter(assessment.input.clone()).await }).catch_unwind();
        let result = tokio::select! {
            biased;
            _=entry.cancelled()=>Err(ToolRuntimeError::Unavailable),
            _=assessment.cancelled()=>Err(ToolRuntimeError::Unavailable),
            result=attempt=>result.unwrap_or(Err(ToolRuntimeError::Unavailable)),
        };
        let value = match result {
            Ok(value) => value,
            Err(error) => {
                assessment.fail(error);
                return Err(CallbackError::new("input rewriter failed"));
            }
        };
        if !within_limits(&value, assessment.max_bytes, assessment.max_depth) {
            assessment.fail(ToolRuntimeError::InvalidInput {
                name: assessment.input.call().name.clone(),
                detail: "input rewriter exceeded configured JSON limits".into(),
            });
            return Err(CallbackError::new("input rewriter exceeded value limits"));
        }
        let value = Arc::new(value);
        {
            let mut state = assessment
                .state
                .lock()
                .map_err(|_| CallbackError::new("input rewrite state unavailable"))?;
            // Closing only blocks new claims. An already-started producer may
            // finish normally after an outer wrapper drops its next waiter.
            if state.cancelled
                || !entry.is_active()
                || assessment.input.cancellation().is_cancelled()
                || Instant::now() >= assessment.input.deadline()
            {
                return Err(CallbackError::new(
                    "input rewrite was cancelled before acceptance",
                ));
            }
            state.candidate = Some(value.clone());
        }
        let receipt = Arc::new(ReceiptBinding {
            assessment: Arc::downgrade(&assessment),
            value: value.clone(),
        });
        Ok(ToolInputRewriteReceipt::new(value, receipt))
    }
    pub(crate) async fn intercept(
        entry: ToolInputRewriteBinding,
        layer: Arc<()>,
        call: ListenerCall,
    ) -> Result<ListenerResult, CallbackError> {
        let request = call
            .args::<ToolInputRewriteRequest>()
            .ok_or_else(|| CallbackError::new("missing input rewrite request"))?;
        let assessment = request
            .binding::<Arc<Self>>()
            .ok_or_else(|| CallbackError::new("missing input rewrite assessment"))?
            .clone();
        let _active = assessment.begin(&entry, request, &layer)?;
        let attempt =
            AssertUnwindSafe(async { call.run()?.resolve::<ToolInputRewriteReceipt>().await })
                .catch_unwind();
        let returned = tokio::select! {
            biased;
            _=assessment.cancelled()=>Err(CallbackError::new("input rewrite layer cancelled")),
            result=attempt=>result.unwrap_or_else(|_|Err(CallbackError::new("input rewrite layer panicked"))),
        };
        match returned {
            Ok(receipt) if assessment.valid_receipt(&receipt) => Ok(ListenerResult::value(receipt)),
            Ok(_) => {
                assessment.fail(ToolRuntimeError::Unavailable);
                Err(CallbackError::new("foreign input rewrite receipt"))
            }
            Err(error) => {
                assessment.fail(ToolRuntimeError::Execution {
                    detail: "input rewrite listener failed".into(),
                });
                Err(error)
            }
        }
    }
    fn valid_receipt(&self, receipt: &ToolInputRewriteReceipt) -> bool {
        let Some(binding) = receipt.binding::<Arc<ReceiptBinding>>() else {
            return false;
        };
        binding
            .assessment
            .upgrade()
            .is_some_and(|assessment| std::ptr::eq(assessment.as_ref(), self))
            && std::ptr::eq(receipt.value(), binding.value.as_ref())
            && self.state.lock().is_ok_and(|state| {
                state
                    .candidate
                    .as_ref()
                    .is_some_and(|candidate| Arc::ptr_eq(candidate, &binding.value))
            })
    }
    fn fail(&self, error: ToolRuntimeError) {
        if let Ok(mut state) = self.state.lock() {
            state
                .failed
                .get_or_insert_with(|| super::engine::bounded_error(error, self.max_error_bytes));
            state.closing = true;
            state.cancelled = true;
            state.candidate = None;
        }
        self.stopped.notify_waiters();
        self.changed.notify_waiters();
    }
    fn cancel(&self) {
        self.fail(ToolRuntimeError::Unavailable);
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
    async fn seal(&self) -> Result<Arc<Value>, ToolRuntimeError> {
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
                if state.active == 0 && (!state.claimed || state.completed) {
                    if let Some(error) = &state.failed {
                        return Err(error.clone());
                    }
                    if state.cancelled || !self.binding.is_active() {
                        return Err(ToolRuntimeError::Unavailable);
                    }
                    return state.candidate.clone().ok_or(ToolRuntimeError::Unavailable);
                }
            }
            changed.await;
        }
    }
}
struct Layer(Arc<Assessment>);
impl Drop for Layer {
    fn drop(&mut self) {
        if let Ok(mut state) = self.0.state.lock() {
            state.active = state.active.saturating_sub(1);
        }
        self.0.changed.notify_waiters();
    }
}
struct ProducerCompletion<'a>(&'a Assessment);
impl Drop for ProducerCompletion<'_> {
    fn drop(&mut self) {
        if let Ok(mut state) = self.0.state.lock() {
            state.completed = true;
        }
        self.0.changed.notify_waiters();
    }
}
struct Cancel(Arc<Assessment>);
impl Drop for Cancel {
    fn drop(&mut self) {
        self.0.cancel();
    }
}

pub(super) async fn evaluate(
    entry: &RewriteEntry,
    input: Arc<ToolInputRewriteInput>,
    runtime: &Context,
    cancellation_poll: Duration,
    max_bytes: usize,
    max_depth: usize,
    max_error_bytes: usize,
) -> Result<Arc<Value>, ToolRuntimeError> {
    if !entry.binding.is_active() {
        return Err(ToolRuntimeError::Unavailable);
    }
    let assessment = Arc::new(Assessment {
        binding: entry.binding.clone(),
        input: input.clone(),
        max_bytes,
        max_depth,
        max_error_bytes,
        state: Mutex::new(State::default()),
        changed: Notify::new(),
        stopped: Notify::new(),
    });
    let _cancel = Cancel(assessment.clone());
    let request = ToolInputRewriteRequest::new(input.clone(), assessment.clone());
    let context = runtime
        .with_event_namespace(entry.binding.namespace())
        .map_err(|_| ToolRuntimeError::Unavailable)?;
    let selected = context
        .with_event_routing(entry.binding.routing().clone())
        .events()
        .dispatch::<ToolInputRewriteEvent>(DispatchMode::Waterfall, request.clone())
        .map_err(|_| ToolRuntimeError::Unavailable)?;
    let returned = {
        let dispatched = selected.waterfall(|_| async {
            Err(CallbackError::new("registered input producer absent"))
        });
        tokio::pin!(dispatched);
        tokio::select! {
            biased;
            _=interrupted(entry,&input,cancellation_poll)=>{assessment.cancel();None},
            result=&mut dispatched=>Some(result),
        }
    };
    match &returned {
        Some(Ok(receipt)) if assessment.valid_receipt(receipt) => {}
        _ => assessment.fail(ToolRuntimeError::Unavailable),
    }
    tokio::select! {
        biased;
        _=interrupted(entry,&input,cancellation_poll)=>{assessment.cancel();assessment.seal().await},
        recorded=assessment.seal()=>recorded,
    }
}
async fn interrupted(entry: &RewriteEntry, input: &ToolInputRewriteInput, poll: Duration) {
    let mut tick = tokio::time::interval(poll);
    let deadline = tokio::time::sleep_until(tokio::time::Instant::from_std(input.deadline()));
    tokio::pin!(deadline);
    loop {
        if input.cancellation().is_cancelled()
            || !entry.binding.is_active()
            || Instant::now() >= input.deadline()
        {
            return;
        }
        tokio::select! {biased;_=entry.binding.cancelled()=>return,_=&mut deadline=>return,_=tick.tick()=>{}}
    }
}
