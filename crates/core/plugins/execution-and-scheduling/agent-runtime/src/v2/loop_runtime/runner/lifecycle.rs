//! 单轮执行、生命周期钩子和轮次结算。

use crate::v2::loop_runtime::{
    LOOP_NOTICE_EXTRAS_KEY, LoopContext, LoopEngine, LoopLifecycleStage, LoopStage,
    model::types::LlmOutcome,
};
use agent_runtime_contracts::execution_and_scheduling::{ErrorPhase, LoopErrorReason};

impl LoopEngine {
    /// 审批移交时仅归档，其他轮次发出 TurnEnd 并完成结算。
    ///
    /// 结算结束后取走监听器为下一轮请求的轮间通知：它只在还有下一轮时写入。
    pub(super) async fn run_turn(&self, ctx: &mut LoopContext) {
        if let Some(call) = ctx.internal.resumed_call.take() {
            ctx.turn_mut().tools.calls.push(call);
            self.resume_tool_execution(ctx).await;
        } else {
            self.run_fresh_turn(ctx).await;
        }
        if ctx.internal.handed_off {
            ctx.archive_turn();
            return;
        }
        self.turn_end(ctx).await;
        self.finalize(ctx).await;
        ctx.pending_notice = ctx.payload.extras.remove(LOOP_NOTICE_EXTRAS_KEY);
    }

    /// 按上下文、模型、工具的顺序执行新轮次。
    async fn run_fresh_turn(&self, ctx: &mut LoopContext) {
        self.turn_start(ctx).await;
        self.run_context_assembly(ctx).await;
        self.run_llm_request(ctx).await;
        let has_calls = ctx
            .turn()
            .llm
            .outcome
            .as_ref()
            .is_some_and(LlmOutcome::has_tool_calls);
        if ctx.turn_error().is_some() || !has_calls {
            self.skip_tool_execution(ctx);
        } else {
            self.run_tool_execution(ctx).await;
        }
    }

    /// 在附件收集前后通知扩展，再启动本轮业务。
    async fn turn_start(&self, ctx: &mut LoopContext) {
        for ext in &self.extensions {
            if let Err(error) = ext.before_turn_collect(ctx).await {
                ctx.record_error(ErrorPhase::TurnStart, LoopErrorReason::BeforeHook, error);
                ctx.fail();
                return;
            }
        }
        self.lifecycle_waterfall(ctx, LoopLifecycleStage::BeforeTurnStart)
            .await;
        self.take_stop_signal(ctx);
        for ext in &self.extensions {
            if let Err(error) = ext.after_turn_collect(ctx).await {
                ctx.record_error(ErrorPhase::TurnStart, LoopErrorReason::BeforeHook, error);
                ctx.fail();
                return;
            }
        }
        for ext in &self.extensions {
            if ctx.blocked() {
                break;
            }
            if let Err(e) = ext.turn_start(ctx).await {
                ctx.record_error(ErrorPhase::TurnStart, LoopErrorReason::BeforeHook, e);
                break;
            }
        }
        self.emit_stage(ctx, LoopStage::TurnStart);
    }

    /// 先通知本地扩展和阶段监听器，再执行轮末 Waterfall。
    async fn turn_end(&self, ctx: &mut LoopContext) {
        for ext in &self.extensions {
            if let Err(e) = ext.turn_end(ctx).await {
                ctx.record_error(ErrorPhase::TurnEnd, LoopErrorReason::AfterHook, e);
            }
        }
        self.emit_stage(ctx, LoopStage::TurnEnd);
        self.lifecycle_waterfall(ctx, LoopLifecycleStage::AfterTurnEnd)
            .await;
        self.take_stop_signal(ctx);
    }

    /// 结算一个已开启的轮次：运行结算钩子、检查预算、填写轮次记录并归档。
    ///
    /// 结算钩子失败只记录错误，是否重试由结算后的判定决定。
    async fn finalize(&self, ctx: &mut LoopContext) {
        let mut complete = true;
        for ext in &self.extensions {
            if let Err(e) = ext.finalize(ctx).await {
                ctx.record_error(ErrorPhase::Finalize, LoopErrorReason::FinalizeIncomplete, e);
                complete = false;
            }
        }
        // 放在扩展钩子之后：在钩子里才被受理的中止（见 tests/loop.rs 的
        // `late_abort_in_finalize_returns_interrupted`）同样要留下终止说明。
        self.append_interruption_notice(ctx).await;
        ctx.turn_mut().summary.finalize_complete = complete;
        ctx.check_final_budget();
        self.record_turn_outcome(ctx);
        let (succeeded, stop_reason) = {
            let summary = &ctx.turn().summary;
            (summary.succeeded, summary.stop_reason.clone())
        };
        ctx.archive_turn();
        self.emit_stage(
            ctx,
            LoopStage::Finalized {
                finalize_complete: complete,
                succeeded,
                stop_reason,
            },
        );
    }

    /// 按停止状态填写轮次记录；轮次记录只描述本轮发生的事。
    fn record_turn_outcome(&self, ctx: &mut LoopContext) {
        let (interrupted, stop_reason) = {
            let state = ctx.control.stop.lock().unwrap();
            (state.interrupted(), state.stop_reason().cloned())
        };
        let succeeded =
            !interrupted && stop_reason.is_none() && ctx.turn().summary.errors.is_empty();
        let summary = &mut ctx.turn_mut().summary;
        summary.succeeded = succeeded;
        // 被中断的轮次不写停止原因；中断是运行级的结果，不是某一种停止原因。
        summary.stop_reason = if interrupted { None } else { stop_reason };
    }
}
