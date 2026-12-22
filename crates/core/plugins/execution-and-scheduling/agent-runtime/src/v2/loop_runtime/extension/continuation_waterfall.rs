//! 调用续推扩展并记录决定或监听器错误。

use crate::v2::loop_runtime::{
    Continuation, LOG_TARGET, LoopContext, LoopContinuationInput, LoopContinuationWaterfall,
    LoopEngine,
};
use agent_runtime_contracts::execution_and_scheduling::{ErrorPhase, LoopErrorReason};
use cordis_plugin_sdk::Event as _;
use std::time::Instant;

impl LoopEngine {
    /// 调用续推 waterfall，返回扩展的决定；waterfall 自身出错时按不继续处理。
    /// 没有宿主上下文时不调用任何监听器，按不继续记录。
    pub(in crate::v2::loop_runtime) async fn ask_for_continuation(
        &self,
        ctx: &mut LoopContext,
    ) -> Continuation {
        let Some(plugin_ctx) = self.plugin_ctx.as_ref() else {
            let decision = Continuation::default();
            ctx.record_decision(decision.clone());
            return decision;
        };
        let input = LoopContinuationInput {
            session_id: ctx.input.session_id.clone(),
            run_id: ctx.run_id().clone(),
            turn: ctx.turn().summary.clone(),
            turn_count: ctx.turns().len(),
            tool_call_count: ctx.turn().tools.calls.len(),
            error: ctx.turn_error().cloned(),
        };
        let started = Instant::now();
        agent_telemetry::event!(
            Debug,
            "loop_waterfall_started",
            run_id = ctx.run_id(),
            session_id = &ctx.input.session_id,
        );
        tracing::debug!(
            target: LOG_TARGET,
            session_id = %ctx.input.session_id,
            agent_id = %ctx.input.agent_context.agent_id,
            waterfall = LoopContinuationWaterfall::NAME,
            run_id = %ctx.run_id(),
            "loop_waterfall_started"
        );
        let result = plugin_ctx
            .waterfall::<LoopContinuationWaterfall, _, _>(input, |_| async {
                Ok(Continuation::default())
            })
            .await;
        let outcome = match result {
            Ok(decision) => {
                let has_input = decision
                    .input
                    .as_ref()
                    .is_some_and(|input| !input.is_empty());
                agent_telemetry::event!(
                    Debug,
                    "loop_waterfall_finished",
                    run_id = ctx.run_id(),
                    session_id = &ctx.input.session_id,
                );
                tracing::debug!(
                    target: LOG_TARGET,
                    session_id = %ctx.input.session_id,
                    agent_id = %ctx.input.agent_context.agent_id,
                    waterfall = LoopContinuationWaterfall::NAME,
                    run_id = %ctx.run_id(),
                    elapsed_ms = started.elapsed().as_millis() as u64,
                    outcome = "completed",
                    is_continue = decision.is_continue,
                    has_source = !decision.source.is_empty(),
                    has_reason = !decision.reason.is_empty(),
                    has_input,
                    "loop_waterfall_finished"
                );
                Ok(decision)
            }
            Err(error) => {
                agent_telemetry::event!(
                    Debug,
                    "loop_waterfall_finished",
                    run_id = ctx.run_id(),
                    session_id = &ctx.input.session_id,
                );
                tracing::debug!(
                    target: LOG_TARGET,
                    session_id = %ctx.input.session_id,
                    agent_id = %ctx.input.agent_context.agent_id,
                    waterfall = LoopContinuationWaterfall::NAME,
                    run_id = %ctx.run_id(),
                    elapsed_ms = started.elapsed().as_millis() as u64,
                    outcome = "failed",
                    "loop_waterfall_finished"
                );
                Err(error)
            }
        };
        match outcome {
            Ok(decision) => {
                ctx.record_decision(decision.clone());
                decision
            }
            Err(error) => {
                ctx.record_error(
                    ErrorPhase::Continuation,
                    LoopErrorReason::ContinuationFailed,
                    error.to_string(),
                );
                Continuation::default()
            }
        }
    }
}
