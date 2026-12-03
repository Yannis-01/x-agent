//! 公共业务阶段按钩子、事件、控制检查和适配器调用的协议运行。

use super::*;

impl<C: ContextAssemblyDelegate, M: ModelRequestDelegate, T: ToolExecutionDelegate>
    EngineFactory<C, M, T>
{
    /// 包围一次阶段处理器调用，记录被跳过、失败或完成的事实。
    pub(super) async fn execute_phase(&self, phase: Phase, ctx: &mut LoopContext) -> bool {
        for ext in &self.extensions {
            if ctx.stopped() {
                break;
            }
            if let Err(e) = ext.before(phase, ctx).await {
                ctx.record_error(phase.into(), LoopErrorReason::BeforeHook, e);
                ctx.fatal = true;
                break;
            }
        }
        if let Err(e) = self.waterfall.before(phase, ctx).await {
            ctx.record_error(phase.into(), LoopErrorReason::BeforeHook, e);
            ctx.fatal = true;
        }
        if !self.event(LoopEvent::Before(phase), ctx).await {
            ctx.fatal = true;
        }
        if phase == Phase::ModelRequest {
            ctx.check_model_budget();
        }
        let mut result = PhaseResult::NotExecuted;
        if !ctx.fatal && !ctx.stopped() {
            match self.handler(phase, ctx).await {
                Ok(executed) => {
                    if executed {
                        result = PhaseResult::Completed
                    }
                }
                Err((reason, e)) => {
                    result = PhaseResult::Failed;
                    ctx.record_error(phase.into(), reason, e);
                    if !ctx.recoverable && !ctx.stopped() {
                        ctx.fatal = true;
                    }
                }
            }
        }
        ctx.current.phases.push(PhaseRecord {
            phase,
            result,
            skipped: (result == PhaseResult::NotExecuted).then(|| ctx.skip_reason()),
        });
        for ext in &self.extensions {
            if let Err(e) = ext.after(phase, result, ctx).await {
                ctx.record_error(phase.into(), LoopErrorReason::AfterHook, e);
                ctx.fatal = true;
            }
        }
        if let Err(e) = self.waterfall.after(phase, result, ctx).await {
            ctx.record_error(phase.into(), LoopErrorReason::AfterHook, e);
            ctx.fatal = true;
        }
        if !self.event(LoopEvent::After(phase), ctx).await {
            ctx.fatal = true;
        }
        result == PhaseResult::Completed && !ctx.fatal && !ctx.stopped()
    }

    /// 分派到对应服务并处理阶段专属数据，调用前后分别核对预算和提交事实。
    async fn handler(
        &self,
        phase: Phase,
        ctx: &mut LoopContext,
    ) -> Result<bool, (LoopErrorReason, String)> {
        let cancel = ctx.input.cancellation.clone();
        let run_id = ctx.input.run_id.clone();
        match phase {
            Phase::ContextAssembly => {
                let input = ContextAssemblyInput {
                    run_id,
                    history: ctx.history.clone(),
                    prompt: ctx.input.prompt.clone(),
                    context: ctx.input.agent_context.as_ref().clone(),
                };
                let out = self
                    .context
                    .execute_context_assembly(input, cancel)
                    .await
                    .map_err(|e| match e {
                        ContextAssemblyError::Cancelled => {
                            (LoopErrorReason::Cancelled, "cancelled".into())
                        }
                        ContextAssemblyError::Failed(m) => (LoopErrorReason::HandlerFailed, m),
                    })?;
                ctx.payload.turn.messages = out.messages;
                ctx.add_usage(&out.usage);
            }
            Phase::ModelRequest => {
                let input = ModelRequestInput {
                    run_id,
                    messages: ctx.payload.turn.messages.clone(),
                    context: ctx.input.agent_context.as_ref().clone(),
                };
                let out = self
                    .model
                    .execute_model_request(input, cancel)
                    .await
                    .map_err(|failure| {
                        ctx.record_model_usage(failure.submitted, failure.usage.as_ref());
                        let e = failure.error;
                        ctx.recoverable = matches!(
                            e,
                            ModelRequestError::ContextLimitExceeded(_)
                                | ModelRequestError::Transient(_)
                        );
                        match e {
                            ModelRequestError::Cancelled => {
                                (LoopErrorReason::Cancelled, "cancelled".into())
                            }
                            ModelRequestError::ContextLimitExceeded(m) => {
                                (LoopErrorReason::ContextLimitExceeded, m)
                            }
                            ModelRequestError::Transient(m) => (LoopErrorReason::Transient, m),
                            ModelRequestError::InvalidRequest(m) => {
                                (LoopErrorReason::InvalidRequest, m)
                            }
                            ModelRequestError::Failed(m) => (LoopErrorReason::HandlerFailed, m),
                        }
                    })?;
                ctx.record_model_usage(out.submitted, Some(&out.usage));
                ctx.usage_unknown |= out.usage_unknown;
                ctx.payload.turn.model_response = out.response;
                ctx.payload.turn.tool_calls = out.tool_calls;
            }
            Phase::ToolExecution => {
                let count = u32::try_from(ctx.payload.turn.tool_calls.len()).map_err(|_| {
                    (
                        LoopErrorReason::HandlerFailed,
                        "tool batch too large".into(),
                    )
                })?;
                let total = ctx.report.usage.tool_calls.saturating_add(count);
                if ctx.limits.max_tool_calls.is_some_and(|limit| total > limit) {
                    ctx.stop(StopReason::MaxToolCalls);
                    return Ok(false);
                }
                let input = ToolExecutionInput {
                    run_id,
                    tool_calls: ctx.payload.turn.tool_calls.clone(),
                };
                ctx.current.tools_submitted = count;
                ctx.current.usage.tool_calls = count;
                ctx.report.usage.tool_calls = total;
                let out = self
                    .tools
                    .execute_tool_execution(input, cancel)
                    .await
                    .map_err(|e| match e {
                        ToolExecutionError::Cancelled => {
                            (LoopErrorReason::Cancelled, "cancelled".into())
                        }
                        ToolExecutionError::Failed(m) => (LoopErrorReason::HandlerFailed, m),
                    })?;
                if out.results.len() != count as usize {
                    return Err((
                        LoopErrorReason::HandlerFailed,
                        "tool result count differs from submitted calls".into(),
                    ));
                }
                ctx.payload.turn.tool_results = out.results;
                ctx.add_usage(&out.usage);
            }
        }
        Ok(true)
    }
}
