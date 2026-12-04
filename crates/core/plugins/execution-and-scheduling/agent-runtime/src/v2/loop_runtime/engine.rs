//! 编排每轮阶段、Finalize 和续推。

use super::*;

impl LoopEngine {
    pub(super) fn emit_stage(&self, ctx: &LoopContext, stage: LoopStage) {
        let Some(plugin_ctx) = self.plugin_ctx.as_ref() else {
            return;
        };
        let turn_id = match stage {
            LoopStage::LoopStart | LoopStage::LoopEnd { .. } => None,
            _ => Some(ctx.current.turn_id.clone()),
        };
        let _ = plugin_ctx.emit::<LoopStageEvent>(LoopStageNotification {
            session_id: ctx.input.session_id.clone(),
            run_id: ctx.run_id().clone(),
            turn_id,
            stage,
        });
    }

    pub(super) async fn lifecycle_waterfall(
        &self,
        ctx: &mut LoopContext,
        stage: LoopLifecycleStage,
    ) {
        let Some(plugin_ctx) = self.plugin_ctx.as_ref() else {
            return;
        };
        use LoopLifecycleStage::*;
        let args = LoopLifecycleHook {
            session_id: ctx.input.session_id.clone(),
            run_id: ctx.run_id().clone(),
            turn_id: matches!(stage, BeforeTurnStart | AfterTurnEnd)
                .then(|| ctx.current.turn_id.clone()),
            stage,
            payload: ctx.payload.clone(),
        };
        match plugin_ctx
            .waterfall::<LoopLifecycleWaterfall, _, _>(args, |args| async move { Ok(args.payload) })
            .await
        {
            Ok(payload) => ctx.payload = payload,
            Err(error) => {
                let (phase, reason) = match stage {
                    BeforeLoopStart => (ErrorPhase::LoopStart, LoopErrorReason::BeforeHook),
                    BeforeTurnStart => (ErrorPhase::TurnStart, LoopErrorReason::BeforeHook),
                    AfterTurnEnd => (ErrorPhase::TurnEnd, LoopErrorReason::AfterHook),
                    BeforeLoopEnd => (ErrorPhase::LoopEnd, LoopErrorReason::BeforeHook),
                };
                ctx.record_error(phase, reason, error.to_string());
                ctx.fatal = true;
            }
        }
    }

    /// 开启新一轮前与取消操作共用控制锁，避免已受理取消后再启动续推。
    pub(super) async fn run_turns(&self, ctx: &mut LoopContext, control: &Mutex<Control>) {
        if ctx.stopped() {
            return;
        }
        self.lifecycle_waterfall(ctx, LoopLifecycleStage::BeforeLoopStart)
            .await;
        self.emit_stage(ctx, LoopStage::LoopStart);
        if ctx.fatal {
            return;
        }
        loop {
            // Opening a turn and accepting an abort share one linearization point.
            {
                let mut current = control.lock().unwrap();
                if current.status != LoopStatus::Running || !ctx.allow_turn() {
                    break;
                }
                ctx.open_turn();
                current.turn_count = current.turn_count.saturating_add(1);
            }
            self.run_turn(ctx).await;
            if ctx.fatal || ctx.stopped() {
                break;
            }
            let next = self.continuation(ctx).await;
            let again = next.is_continue;
            ctx.record_continuation(next);
            if !again {
                if ctx.recoverable {
                    ctx.fatal = true;
                }
                break;
            }
            tokio::task::yield_now().await;
        }
    }

    async fn continuation(&self, ctx: &mut LoopContext) -> Continuation {
        if self.plugin_ctx.is_none() {
            return Continuation::default();
        }
        let input = LoopContinuationInput {
            session_id: ctx.input.session_id.clone(),
            run_id: ctx.run_id().clone(),
            turn: ctx.current_turn().clone(),
            turn_count: ctx.turns().len(),
            tool_call_count: ctx.tool_calls.len(),
        };
        let result = self
            .plugin_ctx
            .as_ref()
            .unwrap()
            .waterfall::<LoopContinuationWaterfall, _, _>(input, |_| async {
                Ok(Continuation::default())
            })
            .await;
        match result {
            Ok(decision) => decision,
            Err(error) => {
                ctx.record_error(
                    ErrorPhase::Continuation,
                    LoopErrorReason::ContinuationFailed,
                    error.to_string(),
                );
                ctx.fatal = true;
                Continuation::default()
            }
        }
    }

    /// 已开启的 Turn 始终发出 TurnEnd 并完成结算。
    async fn run_turn(&self, ctx: &mut LoopContext) {
        self.turn_start(ctx).await;
        self.run_context_assembly(ctx).await;
        self.run_llm_request(ctx).await;
        self.run_tool_execution(ctx).await;
        self.turn_end(ctx).await;
        self.finalize(ctx).await;
    }

    async fn turn_start(&self, ctx: &mut LoopContext) {
        self.lifecycle_waterfall(ctx, LoopLifecycleStage::BeforeTurnStart)
            .await;
        for ext in &self.extensions {
            if ctx.fatal || ctx.stopped() {
                break;
            }
            if let Err(e) = ext.turn_start(ctx).await {
                ctx.record_error(ErrorPhase::TurnStart, LoopErrorReason::BeforeHook, e);
                ctx.fatal = true;
                break;
            }
        }
        self.emit_stage(ctx, LoopStage::TurnStart);
    }

    async fn turn_end(&self, ctx: &mut LoopContext) {
        ctx.check_final_budget();
        ctx.current.stop_reason = ctx.report.stop_reason.clone();
        ctx.current.succeeded = ctx.current.errors.is_empty() && !ctx.stopped();
        for ext in &self.extensions {
            if let Err(e) = ext.turn_end(ctx).await {
                ctx.record_error(ErrorPhase::TurnEnd, LoopErrorReason::AfterHook, e);
                ctx.fatal = true;
            }
        }
        self.emit_stage(ctx, LoopStage::TurnEnd);
        self.lifecycle_waterfall(ctx, LoopLifecycleStage::AfterTurnEnd)
            .await;
    }

    async fn finalize(&self, ctx: &mut LoopContext) {
        let mut complete = true;
        for ext in &self.extensions {
            if let Err(e) = ext.finalize(ctx).await {
                ctx.record_error(ErrorPhase::Finalize, LoopErrorReason::FinalizeIncomplete, e);
                complete = false;
                ctx.fatal = true;
            }
        }
        ctx.current.finalize_complete = complete;
        ctx.check_final_budget();
        ctx.current.succeeded = ctx.current.errors.is_empty() && !ctx.stopped();
        ctx.current.stop_reason = ctx.report.stop_reason.clone();
        ctx.remember_model_exchange();
        ctx.report.turns.push(ctx.current.clone());
        ctx.history.push(std::mem::take(&mut ctx.payload.turn));
        self.emit_stage(
            ctx,
            LoopStage::Finalized {
                finalize_complete: ctx.current.finalize_complete,
                succeeded: ctx.current.succeeded,
                stop_reason: ctx.current.stop_reason.clone(),
            },
        );
    }
}
