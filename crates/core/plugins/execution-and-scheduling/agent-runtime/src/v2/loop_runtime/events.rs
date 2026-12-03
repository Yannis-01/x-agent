use super::*;
use cordis_plugin_sdk::Event;
use core_contracts::{SessionId, TurnId};

pub struct LoopStageEvent;

impl Event for LoopStageEvent {
    const NAME: &'static str = "agent-runtime/loop-stage";
    type Args = LoopStageNotification;
    type Output = ();
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LoopStageNotification {
    pub session_id: SessionId,
    pub run_id: RunId,
    pub turn_id: Option<TurnId>,
    pub stage: LoopStage,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LoopStage {
    LoopStart,
    TurnStart,
    Before(Phase),
    After {
        phase: Phase,
        result: PhaseResult,
        skipped: Option<SkipReason>,
        error: Option<LoopErrorReason>,
        tool_call_count: Option<usize>,
    },
    TurnEnd,
    Finalized {
        finalize_complete: bool,
        succeeded: bool,
        stop_reason: Option<StopReason>,
    },
    LoopEnd {
        outcome: LoopOutcome,
        stop_reason: Option<StopReason>,
        turn_count: usize,
    },
}

impl LoopStageNotification {
    pub(super) fn new(ctx: &LoopContext, stage: LoopStage) -> Self {
        let turn_id = match stage {
            LoopStage::LoopStart | LoopStage::LoopEnd { .. } => None,
            _ => Some(ctx.current.turn_id.clone()),
        };
        Self {
            session_id: ctx.input.session_id.clone(),
            run_id: ctx.run_id().clone(),
            turn_id,
            stage,
        }
    }
}

pub struct LoopPhaseWaterfall;

impl Event for LoopPhaseWaterfall {
    const NAME: &'static str = "agent-runtime/loop-phase-waterfall";
    type Args = LoopPhaseHook;
    type Output = LoopPayload;
}

#[derive(Clone)]
pub struct LoopPhaseHook {
    pub session_id: SessionId,
    pub run_id: RunId,
    pub turn_id: TurnId,
    pub phase: Phase,
    /// 前置链为 None，后置链携带阶段处理结果。
    pub result: Option<PhaseResult>,
    pub payload: LoopPayload,
}

/// 监听器可以返回续推决定，或调用 `next.run(input)` 交给下一个监听器。
/// 链尾默认停止续推。
pub struct LoopContinuationWaterfall;

impl Event for LoopContinuationWaterfall {
    const NAME: &'static str = "agent-runtime/loop-continuation-waterfall";
    type Args = LoopContinuationInput;
    type Output = Continuation;
}

#[derive(Clone)]
pub struct LoopContinuationInput {
    pub session_id: SessionId,
    pub run_id: RunId,
    pub turn: TurnSummary,
    pub turn_count: usize,
    pub tool_call_count: usize,
}
