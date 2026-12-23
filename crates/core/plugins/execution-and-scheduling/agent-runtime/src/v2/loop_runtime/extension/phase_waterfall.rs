//! 阶段 Waterfall 的执行适配。

use crate::v2::loop_runtime::{
    LOG_TARGET, LoopContext, LoopEngine, LoopPhaseHook, LoopPhaseWaterfall,
};
use agent_runtime_contracts::execution_and_scheduling::{LoopErrorReason, Phase, PhaseResult};
use cordis_plugin_sdk::Event as _;
use std::time::Instant;

impl LoopEngine {
    /// 执行阶段 waterfall：返回后读取停止信号，再处理它报告的错误。
    ///
    /// 先读停止信号再处理错误：监听器可能既要求停止又返回错误，此时按它要求的停止处理。
    pub(in crate::v2::loop_runtime) async fn run_phase_waterfall(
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

    /// 向监听器传递阶段数据并接收更新后的载荷。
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
        agent_telemetry::event!(
            Debug,
            "loop_waterfall_started",
            run_id = ctx.run_id(),
            turn_id = &ctx.current_turn().turn_id,
            session_id = &ctx.input.session_id,
        );
        tracing::debug!(
            target: LOG_TARGET,
            session_id = %ctx.input.session_id,
            agent_id = %ctx.input.agent_context.agent_id,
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
        agent_telemetry::event!(
            Debug,
            "loop_waterfall_completed",
            run_id = ctx.run_id(),
            turn_id = &ctx.current_turn().turn_id,
            session_id = &ctx.input.session_id,
        );
        tracing::debug!(
            target: LOG_TARGET,
            session_id = %ctx.input.session_id,
            agent_id = %ctx.input.agent_context.agent_id,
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
}
