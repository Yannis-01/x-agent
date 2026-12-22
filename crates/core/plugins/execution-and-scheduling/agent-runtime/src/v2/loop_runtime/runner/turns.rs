//! 受理输入并循环驱动轮次，按每轮结算后的裁决停止或继续。

use super::decision::{TurnCheck, TurnDecision};
use crate::v2::loop_runtime::{
    DefaultLoopHandle, LoopContext, LoopEngine, LoopLifecycleStage, LoopStage,
    session::settlement::InputWrite,
};
use crate::v2::observation::{Observation, outcome_name};
use agent_runtime_contracts::execution_and_scheduling::{ErrorPhase, LoopErrorReason, LoopOutcome};

impl LoopEngine {
    /// 按固定顺序调度轮次：每轮结算后先检查停止条件，出错或模型没有工具调用时询问扩展是否继续。
    pub(in crate::v2::loop_runtime) async fn run_turns(
        &self,
        ctx: &mut LoopContext,
        handle: &DefaultLoopHandle,
    ) {
        if ctx.blocked() {
            return;
        }
        // 审批移交前已经执行过运行和轮次的前置扩展。
        let pending = self.has_saved_approval(ctx);
        if !pending {
            if !self.run_prompt_waterfall(ctx).await {
                return;
            }
            self.lifecycle_waterfall(ctx, LoopLifecycleStage::BeforeLoopStart)
                .await;
            self.take_stop_signal(ctx);
        }
        self.emit_stage(ctx, LoopStage::LoopStart);
        let write = self.append_user_input(ctx).await;
        if pending != ctx.internal.resumed_call.is_some() {
            ctx.internal.input_uncertain = true;
            self.invalidate_approval(ctx);
            return;
        }
        if matches!(write, InputWrite::Failed) {
            return;
        }
        for ext in &self.extensions {
            if let Err(error) = ext
                .input_accepted(ctx, matches!(write, InputWrite::Restored))
                .await
            {
                ctx.record_error(ErrorPhase::LoopStart, LoopErrorReason::AfterHook, error);
                ctx.fail();
                return;
            }
        }
        loop {
            if !handle.try_open_turn(ctx) {
                break;
            }
            let turn = Observation::turn(
                ctx.input.session_id.as_str(),
                ctx.run_id().as_str(),
                ctx.turn().summary.turn_id.as_str(),
            );
            // 整轮在同一 future 作用域内轮询，包括模型流、并行工具和续推裁决。
            let context = turn.as_ref().map(Observation::context);
            let decision = agent_telemetry::Scope::current()
                .turn(ctx.current_turn().turn_id.as_str())
                .during(agent_observation::in_turn(context, self.drive_turn(ctx)))
                .await;
            if let Some(turn) = turn {
                turn.finish(match &decision {
                    TurnDecision::NextTurn => "continued",
                    TurnDecision::Stop(outcome) => outcome_name(outcome),
                });
            }
            ctx.release_turn();
            match decision {
                TurnDecision::NextTurn => {}
                TurnDecision::Stop(_) => break,
            }
            tokio::task::yield_now().await;
        }
    }

    /// 只有确实开轮才写入上一轮留下的通知；轮末扩展也属于本轮。
    async fn drive_turn(&self, ctx: &mut LoopContext) -> TurnDecision {
        self.append_notice(ctx).await;
        self.run_turn(ctx).await;
        let decision = match self.check_turn_end(ctx) {
            TurnCheck::Decided(decision) => decision,
            TurnCheck::Ask { fails } => self.settle_turn_by_continuation(ctx, fails).await,
        };
        if decision == TurnDecision::Stop(LoopOutcome::Failed) {
            ctx.control.stop.lock().unwrap().fail();
        }
        decision
    }
}
