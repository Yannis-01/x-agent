//! 各业务阶段的钩子、事件和业务调用顺序。

use super::*;

impl EngineFactory {
    pub(super) async fn run_context_assembly(&self, ctx: &mut LoopContext) {
        let phase = Phase::ContextAssembly;
        if ctx.fatal || ctx.recoverable || ctx.stopped() {
            ctx.current.phases.push(PhaseRecord {
                phase,
                result: PhaseResult::NotExecuted,
                skipped: Some(ctx.skip_reason()),
            });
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
        if let Err(error) = self.waterfall.before(phase, ctx).await {
            ctx.record_error(phase.into(), LoopErrorReason::BeforeHook, error);
            ctx.fatal = true;
        }
        if !self.event(LoopEvent::Before(phase), ctx).await {
            ctx.fatal = true;
        }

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

        ctx.current.phases.push(PhaseRecord {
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
        if let Err(error) = self.waterfall.after(phase, result, ctx).await {
            ctx.record_error(phase.into(), LoopErrorReason::AfterHook, error);
            ctx.fatal = true;
        }
        if !self.event(LoopEvent::After(phase), ctx).await {
            ctx.fatal = true;
        }
    }

    pub(super) async fn run_llm_request(&self, ctx: &mut LoopContext) {
        let phase = Phase::ModelRequest;
        if ctx.fatal || ctx.recoverable || ctx.stopped() {
            ctx.current.phases.push(PhaseRecord {
                phase,
                result: PhaseResult::NotExecuted,
                skipped: Some(ctx.skip_reason()),
            });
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
        if let Err(error) = self.waterfall.before(phase, ctx).await {
            ctx.record_error(phase.into(), LoopErrorReason::BeforeHook, error);
            ctx.fatal = true;
        }
        if !self.event(LoopEvent::Before(phase), ctx).await {
            ctx.fatal = true;
        }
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

        ctx.current.phases.push(PhaseRecord {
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
        if let Err(error) = self.waterfall.after(phase, result, ctx).await {
            ctx.record_error(phase.into(), LoopErrorReason::AfterHook, error);
            ctx.fatal = true;
        }
        if !self.event(LoopEvent::After(phase), ctx).await {
            ctx.fatal = true;
        }
    }

    pub(super) async fn run_tool_execution(&self, ctx: &mut LoopContext) {
        let phase = Phase::ToolExecution;
        if ctx.fatal || ctx.recoverable || ctx.stopped() {
            ctx.current.phases.push(PhaseRecord {
                phase,
                result: PhaseResult::NotExecuted,
                skipped: Some(ctx.skip_reason()),
            });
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
        if let Err(error) = self.waterfall.before(phase, ctx).await {
            ctx.record_error(phase.into(), LoopErrorReason::BeforeHook, error);
            ctx.fatal = true;
        }
        if !self.event(LoopEvent::Before(phase), ctx).await {
            ctx.fatal = true;
        }

        let result = if ctx.fatal || ctx.stopped() {
            PhaseResult::NotExecuted
        } else {
            self.tool_execution(&ctx.tool_calls).await;
            PhaseResult::Completed
        };

        ctx.current.phases.push(PhaseRecord {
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
        if let Err(error) = self.waterfall.after(phase, result, ctx).await {
            ctx.record_error(phase.into(), LoopErrorReason::AfterHook, error);
            ctx.fatal = true;
        }
        if !self.event(LoopEvent::After(phase), ctx).await {
            ctx.fatal = true;
        }
    }
}
