//! Loop 生命周期扩展点和阶段通知的执行适配。

use crate::v2::loop_runtime::{
    LOG_TARGET, LoopContext, LoopEngine, LoopLifecycleHook, LoopLifecycleStage,
    LoopLifecycleWaterfall, LoopStage, LoopStageEvent, LoopStageNotification,
};
use agent_runtime_contracts::execution_and_scheduling::{ErrorPhase, LoopErrorReason};
use agent_runtime_contracts::services::execution_and_scheduling::events as ev;
use cordis_plugin_sdk::Event as _;
use std::time::Instant;
impl LoopEngine {
    /// 向宿主发布阶段通知，运行级通知不关联具体轮次。
    pub(in crate::v2::loop_runtime) fn emit_stage(&self, ctx: &LoopContext, stage: LoopStage) {
        let Some(plugin_ctx) = self.plugin_ctx.as_ref() else {
            return;
        };
        let turn_id = match stage {
            LoopStage::LoopStart | LoopStage::LoopEnd { .. } => None,
            _ => ctx
                .open_turn_context()
                .map(|turn| turn.summary.turn_id.clone()),
        };
        let _ = plugin_ctx.emit::<LoopStageEvent>(
            ev::EventEnvelope::now(
                LoopStageEvent::NAME,
                LoopStageNotification {
                    session_id: ctx.input.session_id.clone(),
                    run_id: ctx.run_id().clone(),
                    turn_id,
                    stage,
                },
            )
            .with_source(ev::SOURCE)
            .with_session_id(ctx.input.session_id.to_string())
            .with_visibility(LoopStageEvent::VISIBILITY),
        );
    }

    /// 执行一个生命周期 waterfall；返回后读取停止信号，出错时只记录错误。
    ///
    /// 运行开始前出错时还没有可以结算的轮次，所以直接登记失败。
    pub(in crate::v2::loop_runtime) async fn lifecycle_waterfall(
        &self,
        ctx: &mut LoopContext,
        stage: LoopLifecycleStage,
    ) {
        if let Some(plugin_ctx) = self.plugin_ctx.as_ref() {
            let args = LoopLifecycleHook {
                session_id: ctx.input.session_id.clone(),
                run_id: ctx.run_id().clone(),
                turn_id: matches!(
                    stage,
                    LoopLifecycleStage::BeforeTurnStart | LoopLifecycleStage::AfterTurnEnd
                )
                .then(|| ctx.turn().summary.turn_id.clone()),
                stage,
                payload: ctx.lifecycle_payload(),
                // 到此刻为止本次 Run 的累计用量；刚结算的 Turn 的用量只在 Turn 结束后有值。
                run_usage: ctx.usage().clone(),
                turn_usage: (stage == LoopLifecycleStage::AfterTurnEnd)
                    .then(|| ctx.turn().summary.usage.clone()),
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
                waterfall = LoopLifecycleWaterfall::NAME,
                run_id = %ctx.run_id(),
                stage = ?stage,
                "loop_waterfall_started"
            );
            match plugin_ctx
                .waterfall::<LoopLifecycleWaterfall, _, _>(
                    args,
                    |args| async move { Ok(args.payload) },
                )
                .await
            {
                Ok(payload) => {
                    agent_telemetry::event!(
                        Debug,
                        "loop_waterfall_completed",
                        run_id = ctx.run_id(),
                        session_id = &ctx.input.session_id,
                    );
                    tracing::debug!(
                        target: LOG_TARGET,
                        session_id = %ctx.input.session_id,
                        agent_id = %ctx.input.agent_context.agent_id,
                        waterfall = LoopLifecycleWaterfall::NAME,
                        run_id = %ctx.run_id(),
                        stage = ?stage,
                        elapsed_ms = started.elapsed().as_millis() as u64,
                        "loop_waterfall_completed"
                    );
                    ctx.adopt_payload(payload);
                }
                Err(error) => {
                    agent_telemetry::event!(
                        Debug,
                        "loop_waterfall_failed",
                        run_id = ctx.run_id(),
                        session_id = &ctx.input.session_id,
                    );
                    tracing::debug!(
                        target: LOG_TARGET,
                        session_id = %ctx.input.session_id,
                        agent_id = %ctx.input.agent_context.agent_id,
                        waterfall = LoopLifecycleWaterfall::NAME,
                        run_id = %ctx.run_id(),
                        stage = ?stage,
                        elapsed_ms = started.elapsed().as_millis() as u64,
                        "loop_waterfall_failed"
                    );
                    self.record_hook_error(ctx, stage, error.to_string());
                }
            }
        }
        self.take_stop_signal(ctx);
    }

    /// 记录生命周期 waterfall 的错误；运行开始前出错时直接登记失败。
    fn record_hook_error(&self, ctx: &mut LoopContext, stage: LoopLifecycleStage, error: String) {
        let (phase, reason) = match stage {
            LoopLifecycleStage::BeforeLoopStart => {
                (ErrorPhase::LoopStart, LoopErrorReason::BeforeHook)
            }
            LoopLifecycleStage::BeforeTurnStart => {
                (ErrorPhase::TurnStart, LoopErrorReason::BeforeHook)
            }
            LoopLifecycleStage::AfterTurnEnd => (ErrorPhase::TurnEnd, LoopErrorReason::AfterHook),
            LoopLifecycleStage::BeforeLoopEnd => (ErrorPhase::LoopEnd, LoopErrorReason::BeforeHook),
        };
        ctx.record_error(phase, reason, error);
        if stage == LoopLifecycleStage::BeforeLoopStart {
            ctx.fail();
        }
    }

    /// 读取 waterfall 监听器写入的停止信号，登记为扩展要求的停止，然后清空信号。
    pub(in crate::v2::loop_runtime) fn take_stop_signal(&self, ctx: &mut LoopContext) {
        if let Some(signal) = ctx.payload.stop_signal.take() {
            ctx.stop(signal.stop_reason);
        }
    }
}
