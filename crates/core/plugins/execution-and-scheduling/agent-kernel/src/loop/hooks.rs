//! Compatibility port for the v2 Loop lifecycle, phase and continuation
//! extension points. The state machine owns durable execution; this port owns
//! Cordis-independent delivery of the existing extension contracts.

use std::sync::Arc;

use agent_runtime_contracts::execution_and_scheduling::{
    AgentContext, Continuation, LoopOutcome, LoopPayload, Phase, PhaseResult, StopReason,
    StopSignal, TurnSummary, UsageSummary,
};
use agent_runtime_contracts::services::execution_and_scheduling::{
    LoopContinuationInput, LoopLifecycleHook, LoopLifecycleStage, LoopPhaseHook, LoopStage,
};
use core_contracts::agent_kernel::RunId;
use core_contracts::{SessionId, TurnId};
use futures_util::future::BoxFuture;

/// Host binding needed by the legacy LoopPayload. It is runtime context, not
/// model input and not part of the durable RunBinding digest.
#[derive(Clone, Debug)]
pub struct LoopHostContext {
    pub session_id: SessionId,
    pub run_id: RunId,
    pub agent_context: Arc<AgentContext>,
}

/// Runtime-owned lookup of legacy host context for one logical Turn.
pub trait LoopHostContexts: Send + Sync {
    fn context_for(&self, turn_id: &TurnId, run_id: &RunId) -> Option<LoopHostContext>;
    fn register(&self, context: LoopHostContext, turn_id: TurnId);
    fn remove(&self, run_id: &RunId);
}

/// Observable state used to project the existing LoopPayload and TurnSummary.
#[derive(Clone, Debug, Default)]
pub struct LoopHookSnapshot {
    pub payload: LoopPayload,
    pub summary: TurnSummary,
    pub usage: UsageSummary,
}

/// Result of a legacy extension boundary. Payload replacements affect only
/// work that has not yet been submitted; committed facts remain immutable.
#[derive(Clone, Debug, Default)]
pub struct LoopHookDecision {
    pub payload: LoopPayload,
    pub stop: Option<StopReason>,
}

/// Delivery of the existing v2 extension contracts.
pub trait LoopHooks: Send + Sync {
    fn lifecycle<'a>(
        &'a self,
        hook: LoopLifecycleHook,
    ) -> BoxFuture<'a, Result<LoopHookDecision, String>>;
    fn phase<'a>(&'a self, hook: LoopPhaseHook) -> BoxFuture<'a, Result<LoopHookDecision, String>>;
    fn continuation<'a>(
        &'a self,
        input: LoopContinuationInput,
    ) -> BoxFuture<'a, Result<Continuation, String>>;
    fn stage<'a>(
        &'a self,
        stage: LoopStage,
        context: LoopHostContext,
        turn_id: Option<TurnId>,
    ) -> BoxFuture<'a, ()>;
}

/// No-op hooks for embedders that do not host the v2 extension contracts.
#[derive(Default)]
pub struct NoopLoopHooks;

impl LoopHooks for NoopLoopHooks {
    fn lifecycle<'a>(
        &'a self,
        hook: LoopLifecycleHook,
    ) -> BoxFuture<'a, Result<LoopHookDecision, String>> {
        Box::pin(async move {
            Ok(LoopHookDecision {
                payload: hook.payload,
                stop: None,
            })
        })
    }
    fn phase<'a>(&'a self, hook: LoopPhaseHook) -> BoxFuture<'a, Result<LoopHookDecision, String>> {
        Box::pin(async move {
            Ok(LoopHookDecision {
                payload: hook.payload,
                stop: None,
            })
        })
    }
    fn continuation<'a>(
        &'a self,
        _input: LoopContinuationInput,
    ) -> BoxFuture<'a, Result<Continuation, String>> {
        Box::pin(async { Ok(Continuation::default()) })
    }
    fn stage<'a>(
        &'a self,
        _stage: LoopStage,
        _context: LoopHostContext,
        _turn_id: Option<TurnId>,
    ) -> BoxFuture<'a, ()> {
        Box::pin(async {})
    }
}

/// Stop reason from the existing payload stop signal.
pub fn stop_reason(signal: Option<StopSignal>) -> Option<StopReason> {
    signal.map(|signal| signal.stop_reason)
}
