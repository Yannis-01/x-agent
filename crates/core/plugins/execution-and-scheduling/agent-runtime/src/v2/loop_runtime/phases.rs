//! 各业务阶段的钩子、事件和业务调用顺序。

use super::{LoopContext, LoopEngine, LoopPhaseHook, LoopPhaseWaterfall, LoopStage};
use agent_runtime_contracts::execution_and_scheduling::{
    LoopErrorReason, Phase, PhaseRecord, PhaseResult,
};

impl LoopEngine {
    pub(super) async fn run_context_assembly(&self, ctx: &mut LoopContext) {
        let phase = Phase::ContextAssembly;
        if ctx.fatal || ctx.recoverable || ctx.stopped() {
            ctx.current_turn.summary.phases.push(PhaseRecord {
                phase,
                result: PhaseResult::NotExecuted,
                skipped: Some(ctx.skip_reason()),
            });
            self.emit_phase_result(ctx);
            return;
        }

        for ext in &self.extensions {
            if ctx.stopped() {
                break;
            }
            if let Err(error) = ext.before(phase, ctx).await {
                ctx.record_error(phase.into(), LoopErrorReason::BeforeHook, error);
                ctx.fatal = true;
                break;
            }
        }
        if let Err(error) = self.phase_waterfall(ctx, phase, None).await {
            ctx.record_error(phase.into(), LoopErrorReason::BeforeHook, error);
            ctx.fatal = true;
        }
        self.emit_stage(ctx, LoopStage::Before(phase));

        let result = if ctx.fatal || ctx.stopped() {
            PhaseResult::NotExecuted
        } else {
            let context_assembly_rsp = self.context_assembly(ctx).await;
            match context_assembly_rsp {
                Ok(()) => PhaseResult::Completed,
                Err((reason, error)) => {
                    ctx.record_error(phase.into(), reason, error);
                    if !ctx.recoverable && !ctx.stopped() {
                        ctx.fatal = true;
                    }
                    PhaseResult::Failed
                }
            }
        };

        ctx.current_turn.summary.phases.push(PhaseRecord {
            phase,
            result,
            skipped: (result == PhaseResult::NotExecuted).then(|| ctx.skip_reason()),
        });
        for ext in &self.extensions {
            if let Err(error) = ext.after(phase, result, ctx).await {
                ctx.record_error(phase.into(), LoopErrorReason::AfterHook, error);
                ctx.fatal = true;
            }
        }
        if let Err(error) = self.phase_waterfall(ctx, phase, Some(result)).await {
            ctx.record_error(phase.into(), LoopErrorReason::AfterHook, error);
            ctx.fatal = true;
        }
        self.emit_phase_result(ctx);
    }

    pub(super) async fn run_llm_request(&self, ctx: &mut LoopContext) {
        let phase = Phase::ModelRequest;
        if ctx.fatal || ctx.recoverable || ctx.stopped() {
            ctx.current_turn.summary.phases.push(PhaseRecord {
                phase,
                result: PhaseResult::NotExecuted,
                skipped: Some(ctx.skip_reason()),
            });
            self.emit_phase_result(ctx);
            return;
        }

        for ext in &self.extensions {
            if ctx.stopped() {
                break;
            }
            if let Err(error) = ext.before(phase, ctx).await {
                ctx.record_error(phase.into(), LoopErrorReason::BeforeHook, error);
                ctx.fatal = true;
                break;
            }
        }
        if let Err(error) = self.phase_waterfall(ctx, phase, None).await {
            ctx.record_error(phase.into(), LoopErrorReason::BeforeHook, error);
            ctx.fatal = true;
        }
        self.emit_stage(ctx, LoopStage::Before(phase));
        ctx.check_model_budget();

        let result = if ctx.fatal || ctx.stopped() {
            PhaseResult::NotExecuted
        } else {
            let llm_request_rsp = self.llm_request(ctx).await;
            match llm_request_rsp {
                Ok(()) => PhaseResult::Completed,
                Err((reason, error)) => {
                    ctx.record_error(phase.into(), reason, error);
                    if !ctx.recoverable && !ctx.stopped() {
                        ctx.fatal = true;
                    }
                    PhaseResult::Failed
                }
            }
        };

        ctx.current_turn.summary.phases.push(PhaseRecord {
            phase,
            result,
            skipped: (result == PhaseResult::NotExecuted).then(|| ctx.skip_reason()),
        });
        for ext in &self.extensions {
            if let Err(error) = ext.after(phase, result, ctx).await {
                ctx.record_error(phase.into(), LoopErrorReason::AfterHook, error);
                ctx.fatal = true;
            }
        }
        if let Err(error) = self.phase_waterfall(ctx, phase, Some(result)).await {
            ctx.record_error(phase.into(), LoopErrorReason::AfterHook, error);
            ctx.fatal = true;
        }
        self.emit_phase_result(ctx);
    }

    pub(super) async fn run_tool_execution(&self, ctx: &mut LoopContext) {
        let phase = Phase::ToolExecution;
        if ctx.fatal || ctx.recoverable || ctx.stopped() {
            ctx.current_turn.summary.phases.push(PhaseRecord {
                phase,
                result: PhaseResult::NotExecuted,
                skipped: Some(ctx.skip_reason()),
            });
            self.emit_phase_result(ctx);
            return;
        }

        for ext in &self.extensions {
            if ctx.stopped() {
                break;
            }
            if let Err(error) = ext.before(phase, ctx).await {
                ctx.record_error(phase.into(), LoopErrorReason::BeforeHook, error);
                ctx.fatal = true;
                break;
            }
        }
        if let Err(error) = self.phase_waterfall(ctx, phase, None).await {
            ctx.record_error(phase.into(), LoopErrorReason::BeforeHook, error);
            ctx.fatal = true;
        }
        self.emit_stage(ctx, LoopStage::Before(phase));

        let result = if ctx.fatal || ctx.stopped() {
            PhaseResult::NotExecuted
        } else {
            self.tool_execution(&ctx.current_turn.tool_calls).await;
            PhaseResult::Completed
        };

        ctx.current_turn.summary.phases.push(PhaseRecord {
            phase,
            result,
            skipped: (result == PhaseResult::NotExecuted).then(|| ctx.skip_reason()),
        });
        for ext in &self.extensions {
            if let Err(error) = ext.after(phase, result, ctx).await {
                ctx.record_error(phase.into(), LoopErrorReason::AfterHook, error);
                ctx.fatal = true;
            }
        }
        if let Err(error) = self.phase_waterfall(ctx, phase, Some(result)).await {
            ctx.record_error(phase.into(), LoopErrorReason::AfterHook, error);
            ctx.fatal = true;
        }
        self.emit_phase_result(ctx);
    }

    async fn phase_waterfall(
        &self,
        ctx: &mut LoopContext,
        phase: Phase,
        result: Option<PhaseResult>,
    ) -> Result<(), String> {
        if self.plugin_ctx.is_none() {
            return Ok(());
        }
        let args = LoopPhaseHook {
            session_id: ctx.input.session_id.clone(),
            run_id: ctx.run_id().clone(),
            turn_id: ctx.current_turn.summary.turn_id.clone(),
            phase,
            result,
            payload: ctx.payload.clone(),
        };
        ctx.payload = self
            .plugin_ctx
            .as_ref()
            .unwrap()
            .waterfall::<LoopPhaseWaterfall, _, _>(args, |args| async move { Ok(args.payload) })
            .await
            .map_err(|error| error.to_string())?;
        Ok(())
    }

    fn emit_phase_result(&self, ctx: &LoopContext) {
        let record = ctx
            .current_turn
            .summary
            .phases
            .last()
            .expect("phase result was recorded");
        let error = ctx
            .current_turn
            .summary
            .errors
            .iter()
            .find(|error| error.phase == record.phase.into())
            .map(|error| error.reason);
        self.emit_stage(
            ctx,
            LoopStage::After {
                phase: record.phase,
                result: record.result,
                skipped: record.skipped.clone(),
                error,
                tool_call_count: (record.phase == Phase::ModelRequest
                    && record.result == PhaseResult::Completed
                    && ctx.current_turn.summary.model_submitted)
                    .then_some(ctx.current_turn.tool_calls.len()),
            },
        );
    }
}
