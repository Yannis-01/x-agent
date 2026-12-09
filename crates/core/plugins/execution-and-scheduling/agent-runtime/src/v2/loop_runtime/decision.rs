//! 每轮结算后的判定：按固定顺序检查停止条件，决定进入下一轮还是结束运行。

use super::{LoopContext, LoopEngine};
use agent_runtime_contracts::execution_and_scheduling::LoopOutcome;
#[cfg(test)]
use agent_runtime_contracts::execution_and_scheduling::{
    ErrorPhase, LoopError, LoopErrorReason, LoopInput, LoopLimits, Prompt, StopReason,
};

/// 每轮结算后的检查结果：进入下一轮，或以某个运行结果结束。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum TurnDecision {
    /// 进入下一轮。
    NextTurn,
    /// 结束运行，并携带运行结果。
    Stop(LoopOutcome),
}

/// 不需要询问扩展就能得出的检查结果。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum TurnCheck {
    /// 本轮出错，需要询问扩展是否重试。
    Retry,
    /// 已经得出结论。
    Decided(TurnDecision),
}

impl LoopEngine {
    /// 按固定顺序检查一个已结算的轮次：中断、扩展叫停、出错、没有工具调用、有工具调用。
    ///
    /// 预算在结算阶段已经登记为停止原因，所以这里不需要再检查预算。
    /// 续轮依据已完成的工具调用块，模型流成功结束后将它们提交给本轮上下文。
    pub(super) fn check_turn_end(&self, ctx: &LoopContext) -> TurnCheck {
        let mut state = ctx.stop.lock().unwrap();
        // 事件持久化失败由发送口直接取消令牌，不经过 abort；结算也必须反映该中断。
        if ctx.is_cancelled() {
            state.interrupt();
        }
        if state.interrupted() {
            return TurnCheck::Decided(TurnDecision::Stop(LoopOutcome::Interrupted));
        }
        if state.stop_reason().is_some() {
            return TurnCheck::Decided(TurnDecision::Stop(LoopOutcome::Stopped));
        }
        if let Some(error) = ctx.turn_error() {
            return if state.already_retried(error.reason) {
                TurnCheck::Decided(TurnDecision::Stop(LoopOutcome::Failed))
            } else {
                TurnCheck::Retry
            };
        }
        if ctx.current_turn.tool_calls.is_empty() {
            TurnCheck::Decided(TurnDecision::Stop(LoopOutcome::Completed))
        } else {
            TurnCheck::Decided(TurnDecision::NextTurn)
        }
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/v2/loop_runtime/decision.rs"]
mod tests;
