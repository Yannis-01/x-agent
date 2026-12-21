//! 根据续推决定检查剩余次数，并在开轮前写入追加输入。

use super::decision::TurnDecision;
use crate::v2::loop_runtime::{Continuation, LoopContext, LoopEngine};
use agent_runtime_contracts::execution_and_scheduling::{
    ErrorPhase, LoopErrorReason, LoopOutcome, StopReason,
};

impl LoopEngine {
    /// 结算后向续推扩展询问是否继续；扩展要求继续时安排下一轮，否则按本轮是否出错结束运行。
    /// 以失败结束的运行由轮次调度统一登记失败。
    ///
    /// 用量未知（流被中止、上游报错没有 usage）不短路为失败：此时错误已经明确，是否重试
    /// 属于业务扩展的策略（响应式压缩、复读检测各自限次），引擎只负责执行决定。没有明确
    /// 错误时，用量未知已在预算检查里登记为停止原因。
    pub(super) async fn settle_turn_by_continuation(
        &self,
        ctx: &mut LoopContext,
        fails: bool,
    ) -> TurnDecision {
        // 用量未知不构成直接失败的理由：扩展拒绝继续时仍按失败结束，本轮的明确错误保留在
        // 轮次与运行记录里。
        let decision = self.ask_for_continuation(ctx).await;
        if !decision.is_continue {
            return if fails {
                TurnDecision::Stop(LoopOutcome::Failed)
            } else {
                TurnDecision::Stop(LoopOutcome::Completed)
            };
        }
        match self.begin_continuation(ctx, &decision).await {
            Ok(next) => next,
            Err(error) => {
                ctx.record_error(
                    ErrorPhase::Continuation,
                    LoopErrorReason::ContinuationFailed,
                    error,
                );
                TurnDecision::Stop(LoopOutcome::Failed)
            }
        }
    }

    /// 安排下一次继续；会超出续推次数上限时改为按预算停止。
    ///
    /// 扩展附带了追加输入时，先把它写入会话；写入失败时返回错误，运行以失败结束。
    async fn begin_continuation(
        &self,
        ctx: &mut LoopContext,
        decision: &Continuation,
    ) -> Result<TurnDecision, String> {
        if continuation_budget_exhausted(ctx) {
            ctx.stop(StopReason::MaxContinuations);
            return Ok(TurnDecision::Stop(LoopOutcome::Stopped));
        }
        self.append_continuation_input(ctx, decision).await?;
        Ok(TurnDecision::NextTurn)
    }
}

/// 返回再开启一轮是否会超出续推次数上限。
fn continuation_budget_exhausted(ctx: &LoopContext) -> bool {
    let opening = ctx.turns().len() + 1;
    ctx.limits()
        .max_continuations
        .is_some_and(|limit| opening > limit as usize + 1)
}
