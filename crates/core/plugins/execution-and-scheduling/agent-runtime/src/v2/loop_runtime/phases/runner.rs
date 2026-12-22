//! 各业务阶段共用的执行骨架：钩子、事件和业务调用的顺序。

use crate::v2::loop_runtime::{LOG_TARGET, LoopContext, LoopEngine, LoopStage};
use agent_runtime_contracts::execution_and_scheduling::{
    LoopErrorReason, Phase, PhaseRecord, PhaseResult, SkipReason, StopReason,
};
use futures_util::future::BoxFuture;

fn log_phase_started(ctx: &LoopContext, phase: Phase) {
    let turn_id = &ctx.current_turn().turn_id;
    agent_telemetry::event!(Debug, "phase_started", turn_id = turn_id);
    tracing::debug!(
        target: LOG_TARGET,
        session_id = %ctx.input.session_id,
        agent_id = %ctx.input.agent_context.agent_id,
        ?phase,
        %turn_id,
        "phase_started"
    );
}

fn log_phase_finished(
    ctx: &LoopContext,
    phase: Phase,
    result: PhaseResult,
    skipped: Option<&SkipReason>,
) {
    let turn_id = &ctx.current_turn().turn_id;
    agent_telemetry::event!(Debug, "phase_finished", turn_id = turn_id);
    tracing::debug!(
        target: LOG_TARGET,
        session_id = %ctx.input.session_id,
        agent_id = %ctx.input.agent_context.agent_id,
        ?phase,
        %turn_id,
        result = ?Some(result),
        skipped = skipped.map(skip_label),
        "phase_finished"
    );
}

/// 只投影阶段跳过的类别。Requested 的说明由扩展提供，原文只留在阶段报告中。
fn skip_label(reason: &SkipReason) -> String {
    match reason {
        SkipReason::Cancelled => "Cancelled".into(),
        SkipReason::PriorError(reason) => format!("PriorError({reason:?})"),
        SkipReason::Stopped(reason) => match reason {
            StopReason::Requested(_) => "Stopped(Requested)",
            StopReason::MaxTurns => "Stopped(MaxTurns)",
            StopReason::MaxTokens => "Stopped(MaxTokens)",
            StopReason::MaxToolCalls => "Stopped(MaxToolCalls)",
            StopReason::MaxContinuations => "Stopped(MaxContinuations)",
            StopReason::UnknownUsage => "Stopped(UnknownUsage)",
            StopReason::ContextLimitReached => "Stopped(ContextLimitReached)",
            StopReason::RecoveryExhausted => "Stopped(RecoveryExhausted)",
            StopReason::StopHookBlocked => "Stopped(StopHookBlocked)",
            _ => "Stopped(Other)",
        }
        .into(),
    }
}

#[cfg(test)]
#[path = "../../../../tests/unit/v2/loop_runtime/phases/runner.rs"]
mod tests;

/// 一个阶段的业务调用结果：成功，或携带错误原因和说明的失败。
type HandlerResult = Result<(), (LoopErrorReason, String)>;

/// 一个阶段的业务调用：接收引擎和上下文，异步返回业务结果。
/// 上下文的借用只持续到这次调用结束。
type PhaseHandler<'a> = BoxFuture<'a, HandlerResult>;

/// 构造阶段业务调用的函数：借用引擎和上下文，返回装箱的业务调用。
type PhaseHandlerFactory = for<'a> fn(&'a LoopEngine, &'a mut LoopContext) -> PhaseHandler<'a>;

impl LoopEngine {
    /// 执行上下文装配阶段。
    pub(in crate::v2::loop_runtime) async fn run_context_assembly(&self, ctx: &mut LoopContext) {
        self.run_phase(ctx, Phase::ContextAssembly, |engine, ctx| {
            Box::pin(
                agent_telemetry::Scope::current()
                    .context()
                    .during(engine.context_assembly(ctx)),
            )
        })
        .await;
    }

    /// 执行模型请求阶段；提交请求之前先检查 token 预算。
    pub(in crate::v2::loop_runtime) async fn run_llm_request(&self, ctx: &mut LoopContext) {
        if ctx.turn_error().is_none() {
            ctx.check_model_budget();
        }
        self.run_phase(ctx, Phase::ModelRequest, |engine, ctx| {
            Box::pin(
                agent_telemetry::Scope::current()
                    .model()
                    .during(engine.llm_request(ctx)),
            )
        })
        .await;
    }

    /// 执行本轮模型返回的工具调用。
    pub(in crate::v2::loop_runtime) async fn run_tool_execution(&self, ctx: &mut LoopContext) {
        self.run_phase(ctx, Phase::ToolExecution, |engine, ctx| {
            Box::pin(engine.tool_execution(ctx))
        })
        .await;
    }

    /// 模型未返回工具调用时，只记录阶段结果；前后仍然留下阶段日志。
    pub(in crate::v2::loop_runtime) fn skip_tool_execution(&self, ctx: &mut LoopContext) {
        let skipped = self.skip_reason(ctx);
        log_phase_started(ctx, Phase::ToolExecution);
        log_phase_finished(
            ctx,
            Phase::ToolExecution,
            PhaseResult::NotExecuted,
            skipped.as_ref(),
        );
        self.record_phase(ctx, Phase::ToolExecution, PhaseResult::NotExecuted, skipped);
        self.emit_phase_result(ctx);
    }

    /// 所有阶段共用的执行顺序。
    ///
    /// 已经停止或本轮已有错误时，阶段记为未执行并直接返回，不调用任何钩子。
    /// 否则依次执行：前置扩展、前置 waterfall、阶段开始事件、业务调用、
    /// 后置扩展、后置 waterfall、阶段结果事件。
    async fn run_phase(&self, ctx: &mut LoopContext, phase: Phase, handler: PhaseHandlerFactory) {
        log_phase_started(ctx, phase);
        if let Some(skipped) = self.skip_reason(ctx) {
            log_phase_finished(ctx, phase, PhaseResult::NotExecuted, Some(&skipped));
            self.record_phase(ctx, phase, PhaseResult::NotExecuted, Some(skipped));
            self.emit_phase_result(ctx);
            return;
        }

        for ext in &self.extensions {
            if ctx.blocked() {
                break;
            }
            if let Err(error) = ext.before(phase, ctx).await {
                ctx.record_error(phase.into(), LoopErrorReason::BeforeHook, error);
                break;
            }
        }
        self.run_phase_waterfall(ctx, phase, None).await;
        self.emit_stage(ctx, LoopStage::Before(phase));

        // 前置钩子可能已经让运行停止，或者让本轮出错；这时不执行业务。
        let (result, skipped) = match self.skip_reason(ctx) {
            Some(skipped) => (PhaseResult::NotExecuted, Some(skipped)),
            None => {
                let result = match handler(self, ctx).await {
                    Ok(()) => PhaseResult::Completed,
                    Err((reason, error)) => {
                        ctx.record_error(phase.into(), reason, error);
                        PhaseResult::Failed
                    }
                };
                (result, None)
            }
        };
        log_phase_finished(ctx, phase, result, skipped.as_ref());
        self.record_phase(ctx, phase, result, skipped);
        if phase == Phase::ModelRequest {
            // 请求提交后只留下摘要：记录这次逻辑请求的标识，便于关联模型服务的调用记录。
            if let Some(request_id) = ctx.turn().llm.request.request_id() {
                agent_telemetry::event!(
                    Debug,
                    "model_request_submitted",
                    model = true,
                    turn_id = &ctx.current_turn().turn_id,
                );
                tracing::debug!(
                    target: LOG_TARGET,
                    session_id = %ctx.input.session_id,
                    agent_id = %ctx.input.agent_context.agent_id,
                    turn_id = %ctx.turn().summary.turn_id,
                    request_id = %request_id,
                    "model_request_submitted"
                );
            }
        }

        if !ctx.internal.handed_off {
            self.complete_phase(ctx, phase, result).await;
        }
    }

    /// 从审批通过后的执行位置继续，避免重复运行前置扩展。
    pub(in crate::v2::loop_runtime) async fn resume_tool_execution(&self, ctx: &mut LoopContext) {
        let phase = Phase::ToolExecution;
        let result = match self.tool_execution(ctx).await {
            Ok(()) => PhaseResult::Completed,
            Err((reason, detail)) => {
                ctx.record_error(phase.into(), reason, detail);
                PhaseResult::Failed
            }
        };
        if !ctx.internal.handed_off {
            self.record_phase(ctx, phase, result, None);
            self.complete_phase(ctx, phase, result).await;
        }
    }

    /// 依次执行阶段后置扩展、Waterfall 并发布结果。
    async fn complete_phase(&self, ctx: &mut LoopContext, phase: Phase, result: PhaseResult) {
        for ext in &self.extensions {
            if let Err(error) = ext.after(phase, result, ctx).await {
                ctx.record_error(phase.into(), LoopErrorReason::AfterHook, error);
            }
        }
        self.run_phase_waterfall(ctx, phase, Some(result)).await;
        self.emit_phase_result(ctx);
    }

    /// 把阶段结果写入本轮记录；阶段没有执行业务时额外记录原因。
    fn record_phase(
        &self,
        ctx: &mut LoopContext,
        phase: Phase,
        result: PhaseResult,
        skipped: Option<SkipReason>,
    ) {
        ctx.turn_mut().summary.phases.push(PhaseRecord {
            phase,
            result,
            skipped,
        });
    }

    /// 返回阶段不执行业务的原因；可以执行时返回空。
    ///
    /// 已经停止时按停止状态说明原因；本轮已有错误时说明是前面的错误导致的。
    fn skip_reason(&self, ctx: &LoopContext) -> Option<SkipReason> {
        let state = ctx.control.stop.lock().unwrap();
        if state.interrupted() {
            return Some(SkipReason::Cancelled);
        }
        if let Some(reason) = state.stop_reason() {
            return Some(SkipReason::Stopped(reason.clone()));
        }
        ctx.turn_error()
            .map(|error| SkipReason::PriorError(error.reason))
    }

    /// 用最新阶段记录和对应错误构造结束通知。
    fn emit_phase_result(&self, ctx: &LoopContext) {
        let summary = &ctx.turn().summary;
        let record = summary.phases.last().expect("phase result was recorded");
        let error = summary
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
                    && summary.model_submitted)
                    .then_some(ctx.turn().tools.calls.len()),
            },
        );
    }
}
