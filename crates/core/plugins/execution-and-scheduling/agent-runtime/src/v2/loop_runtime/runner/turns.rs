//! 受理输入并循环驱动轮次，按每轮结算后的裁决停止或继续。

use super::decision::{TurnCheck, TurnDecision};
use crate::v2::loop_runtime::{
    DefaultLoopHandle, LoopContext, LoopEngine, LoopLifecycleStage, LoopStage,
    session::settlement::InputWrite,
};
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
            // 上一轮结束后监听器请求的通知在下一轮开始前写入。走到这里说明这一轮确实会开始：
            // 设置通知的那一轮是最后一轮时，没有下一轮，通知不写入。
            self.append_notice(ctx).await;
            self.run_turn(ctx).await;
            let check = self.check_turn_end(ctx);
            let decision = match check {
                TurnCheck::Decided(decision) => decision,
                TurnCheck::Ask { fails } => self.settle_turn_by_continuation(ctx, fails).await,
            };
            // 以失败结束的运行统一在这里登记，无论失败来自哪一条判定。
            if decision == TurnDecision::Stop(LoopOutcome::Failed) {
                ctx.control.stop.lock().unwrap().fail();
            }
            ctx.release_turn();
            match decision {
                TurnDecision::NextTurn => {}
                TurnDecision::Stop(_) => break,
            }
            tokio::task::yield_now().await;
        }
    }
}
