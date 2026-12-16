//! Typed extension boundaries carrying execution facts, without product context.

use agent_core_spec::TurnId;
use agent_core_spec::agent_kernel::{FactEnvelope, KernelError, RunId};
use futures_util::future::BoxFuture;

/// Execution stage at which an extension may observe or replace unsubmitted input.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LoopLifecycleStage {
    /// Before the first iteration.
    BeforeLoopStart,
    /// Before assembling an iteration.
    BeforeTurnStart,
    /// After settling an iteration.
    AfterTurnEnd,
    /// Before publishing the final loop notification.
    BeforeLoopEnd,
}

/// A stage within one execution iteration.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Phase {
    /// Constructing model context from committed history.
    ContextAssembly,
    /// Preparing and dispatching a model request.
    ModelRequest,
    /// Authorizing and settling tool calls.
    ToolExecution,
}

/// Settlement of an iteration stage.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PhaseResult {
    /// The stage completed.
    Completed,
    /// The stage failed.
    Failed,
    /// The stage did not run.
    NotExecuted,
}

/// An observed iteration stage.
#[derive(Clone, Debug)]
pub struct PhaseRecord {
    /// Stage that settled.
    pub phase: Phase,
    /// Settlement classification.
    pub result: PhaseResult,
    /// Presence marks a deliberately skipped stage.
    pub skipped: Option<()>,
}

/// The kernel interprets only whether a host requests a stop, never its product reason.
#[derive(Clone, Debug)]
pub enum StopReason {
    /// The iteration budget was exhausted.
    MaxTurns,
    /// Opaque host-owned reason, interpreted only by the host adapter.
    Extension(String),
}

/// Settled execution classification used in notifications.
#[derive(Clone, Copy, Debug)]
pub enum LoopOutcome {
    /// Normal completion.
    Completed,
    /// Cancellation interrupted execution.
    Interrupted,
    /// An explicit stop request ended execution.
    Stopped,
    /// Execution failed.
    Failed,
}

/// Read-only notification at a durable execution boundary.
#[derive(Clone, Debug)]
pub enum LoopStage {
    /// The loop was admitted.
    LoopStart,
    /// An iteration started.
    TurnStart,
    /// A stage is about to execute.
    Before(Phase),
    /// A stage settled.
    After {
        /// Settled stage.
        phase: Phase,
        /// Settlement classification.
        result: PhaseResult,
        /// Whether the stage was skipped.
        skipped: Option<()>,
        /// Whether an extension error occurred.
        error: Option<()>,
        /// Number of tool calls when applicable.
        tool_call_count: Option<usize>,
    },
    /// An iteration ended.
    TurnEnd,
    /// Finalization settled.
    Finalized {
        /// Whether finalization completed.
        finalize_complete: bool,
        /// Whether execution succeeded.
        succeeded: bool,
        /// Optional requested stop reason.
        stop_reason: Option<StopReason>,
    },
    /// Final loop notification.
    LoopEnd {
        /// Execution classification.
        outcome: LoopOutcome,
        /// Optional requested stop reason.
        stop_reason: Option<StopReason>,
        /// Number of settled iterations.
        turn_count: usize,
    },
}

/// Immutable execution snapshot provided to optional host extensions.
#[derive(Clone, Debug)]
pub struct HookSnapshot {
    /// Owning turn.
    pub turn_id: TurnId,
    /// Owning run.
    pub run_id: RunId,
    /// Committed execution facts, never speculative tool results.
    pub facts: Vec<FactEnvelope>,
    /// Settled stages of the current iteration.
    pub phases: Vec<PhaseRecord>,
    /// Stop request currently adopted by the driver.
    pub stop_reason: Option<StopReason>,
    /// Number of committed model replies.
    pub reply_count: u64,
    /// Number of tool calls in the current run view.
    pub tool_call_count: usize,
}

/// Only not-yet-submitted input and an explicit stop request can be changed.
#[derive(Clone, Debug, Default)]
pub struct HookDecision {
    /// Replacement input for the next undispatched request.
    pub input: Option<String>,
    /// Explicit request to stop at the next fact boundary.
    pub stop: Option<StopReason>,
}

/// Optional extension mechanism; all four execution ports remain mandatory.
pub trait LoopHooks: Send + Sync {
    /// Observes a lifecycle boundary and optionally changes future input.
    fn lifecycle<'a>(
        &'a self,
        stage: LoopLifecycleStage,
        snapshot: HookSnapshot,
    ) -> BoxFuture<'a, Result<HookDecision, KernelError>>;
    /// Observes a stage before execution or after settlement.
    fn phase<'a>(
        &'a self,
        phase: Phase,
        result: Option<PhaseResult>,
        snapshot: HookSnapshot,
    ) -> BoxFuture<'a, Result<HookDecision, KernelError>>;
    /// Supplies optional input for a further iteration.
    fn continuation<'a>(
        &'a self,
        snapshot: HookSnapshot,
    ) -> BoxFuture<'a, Result<Option<String>, KernelError>>;
    /// Publishes a read-only stage notification.
    fn stage<'a>(
        &'a self,
        stage: LoopStage,
        turn_id: TurnId,
        run_id: RunId,
        turn_scoped: bool,
    ) -> BoxFuture<'a, ()>;
}

/// Hosts without extensions execute without product context or a working directory.
#[derive(Default)]
pub struct NoopLoopHooks;

impl LoopHooks for NoopLoopHooks {
    fn lifecycle<'a>(
        &'a self,
        _: LoopLifecycleStage,
        _: HookSnapshot,
    ) -> BoxFuture<'a, Result<HookDecision, KernelError>> {
        Box::pin(async { Ok(HookDecision::default()) })
    }
    fn phase<'a>(
        &'a self,
        _: Phase,
        _: Option<PhaseResult>,
        _: HookSnapshot,
    ) -> BoxFuture<'a, Result<HookDecision, KernelError>> {
        Box::pin(async { Ok(HookDecision::default()) })
    }
    fn continuation<'a>(
        &'a self,
        _: HookSnapshot,
    ) -> BoxFuture<'a, Result<Option<String>, KernelError>> {
        Box::pin(async { Ok(None) })
    }
    fn stage<'a>(&'a self, _: LoopStage, _: TurnId, _: RunId, _: bool) -> BoxFuture<'a, ()> {
        Box::pin(async {})
    }
}
