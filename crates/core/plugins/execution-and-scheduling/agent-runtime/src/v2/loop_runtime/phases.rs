//! 各业务阶段共用的执行骨架：钩子、事件和业务调用的顺序。

use super::{LoopContext, LoopEngine, LoopPhaseHook, LoopPhaseWaterfall, LoopStage};
use agent_runtime_contracts::execution_and_scheduling::{
    LoopErrorReason, Phase, PhaseRecord, PhaseResult, SkipReason,
};
use cordis_plugin_sdk::Event as _;
use futures_util::future::BoxFuture;
use std::time::Instant;

/// 一个阶段的业务调用结果：成功，或携带错误原因和说明的失败。
type HandlerResult = Result<(), (LoopErrorReason, String)>;

/// 一个阶段的业务调用：接收引擎和上下文，异步返回业务结果。
/// 上下文的借用只持续到这次调用结束。
type PhaseHandler<'a> = BoxFuture<'a, HandlerResult>;

/// 构造阶段业务调用的函数：借用引擎和上下文，返回装箱的业务调用。
type PhaseHandlerFactory = for<'a> fn(&'a LoopEngine, &'a mut LoopContext) -> PhaseHandler<'a>;

/// 当前轮次在日志中的摘要：只保留判断阶段进展所需的事实。
///
impl LoopEngine {
    /// 执行上下文装配阶段。
    pub(super) async fn run_context_assembly(&self, ctx: &mut LoopContext) {
        self.run_phase(ctx, Phase::ContextAssembly, |engine, ctx| {
            Box::pin(engine.context_assembly(ctx))
        })
        .await;
    }

    /// 执行模型请求阶段；提交请求之前先检查 token 预算。
    pub(super) async fn run_llm_request(&self, ctx: &mut LoopContext) {
        if ctx.turn_error().is_none() {
            ctx.check_model_budget();
        }
        self.run_phase(ctx, Phase::ModelRequest, |engine, ctx| {
            Box::pin(engine.llm_request(ctx))
        })
        .await;
    }

    /// 执行本轮模型返回的工具调用。
    pub(super) async fn run_tool_execution(&self, ctx: &mut LoopContext) {
        self.run_phase(ctx, Phase::ToolExecution, |engine, ctx| {
            Box::pin(engine.tool_execution(ctx))
        })
        .await;
    }

    /// 模型未返回工具调用时，只记录阶段结果；前后仍然留下阶段日志。
    pub(super) fn skip_tool_execution(&self, ctx: &mut LoopContext) {
        let skipped = self.skip_reason(ctx);
        tracing::debug!(
            target: super::LOG_TARGET,
            phase = ?Phase::ToolExecution,
            turn_id = %ctx.turn().summary.turn_id,
            "phase_started"
        );
        tracing::debug!(
            target: super::LOG_TARGET,
            phase = ?Phase::ToolExecution,
            turn_id = %ctx.turn().summary.turn_id,
            result = ?Some(PhaseResult::NotExecuted),
            skipped = ?skipped.as_ref(),
            "phase_finished"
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
        tracing::debug!(
            target: super::LOG_TARGET,
            phase = ?phase,
            turn_id = %ctx.turn().summary.turn_id,
            "phase_started"
        );
        if let Some(skipped) = self.skip_reason(ctx) {
            tracing::debug!(
                target: super::LOG_TARGET,
                phase = ?phase,
                turn_id = %ctx.turn().summary.turn_id,
                result = ?Some(PhaseResult::NotExecuted),
                skipped = ?Some(&skipped),
                "phase_finished"
            );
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
        tracing::debug!(
            target: super::LOG_TARGET,
            phase = ?phase,
            turn_id = %ctx.turn().summary.turn_id,
            result = ?Some(result),
            skipped = ?skipped.as_ref(),
            "phase_finished"
        );
        self.record_phase(ctx, phase, result, skipped);
        if phase == Phase::ModelRequest {
            // 请求提交后只留下摘要：记录这次逻辑请求的标识，便于关联模型服务的调用记录。
            if let Some(request_id) = ctx.turn().llm.request.request_id() {
                tracing::debug!(
                    target: super::LOG_TARGET,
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

    pub(super) async fn resume_tool_execution(&self, ctx: &mut LoopContext) {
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

    /// 执行阶段 waterfall：返回后读取停止信号，再处理它报告的错误。
    ///
    /// 先读停止信号再处理错误：监听器可能既要求停止又返回错误，此时按它要求的停止处理。
    async fn run_phase_waterfall(
        &self,
        ctx: &mut LoopContext,
        phase: Phase,
        result: Option<PhaseResult>,
    ) {
        let outcome = self.phase_waterfall(ctx, phase, result).await;
        self.take_stop_signal(ctx);
        if let Err(error) = outcome {
            let reason = match result {
                None => LoopErrorReason::BeforeHook,
                Some(_) => LoopErrorReason::AfterHook,
            };
            ctx.record_error(phase.into(), reason, error);
        }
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

    async fn phase_waterfall(
        &self,
        ctx: &mut LoopContext,
        phase: Phase,
        result: Option<PhaseResult>,
    ) -> Result<(), String> {
        let Some(plugin_ctx) = self.plugin_ctx.as_ref() else {
            return Ok(());
        };
        let args = LoopPhaseHook {
            session_id: ctx.input.session_id.clone(),
            run_id: ctx.run_id().clone(),
            turn_id: ctx.turn().summary.turn_id.clone(),
            phase,
            result,
            payload: ctx.phase_payload(),
        };
        let started = Instant::now();
        tracing::debug!(
            target: super::LOG_TARGET,
            waterfall = LoopPhaseWaterfall::NAME,
            run_id = %ctx.run_id(),
            turn_id = %ctx.turn().summary.turn_id,
            phase = ?phase,
            stage = if result.is_some() { "after" } else { "before" },
            "loop_waterfall_started"
        );
        let payload = plugin_ctx
            .waterfall::<LoopPhaseWaterfall, _, _>(args, |args| async move { Ok(args.payload) })
            .await
            .map_err(|error| error.to_string())?;
        tracing::debug!(
            target: super::LOG_TARGET,
            waterfall = LoopPhaseWaterfall::NAME,
            run_id = %ctx.run_id(),
            turn_id = %ctx.turn().summary.turn_id,
            phase = ?phase,
            stage = if result.is_some() { "after" } else { "before" },
            elapsed_ms = started.elapsed().as_millis() as u64,
            "loop_waterfall_completed"
        );
        ctx.adopt_payload(payload);
        Ok(())
    }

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
