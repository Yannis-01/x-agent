//! Loop 用户输入前置 waterfall 的执行侧适配。
//!
//! 该链路在用户输入写入会话前发布，监听器可以完整替换本次 Run 的 `Prompt`，
//! 或在输入落库前拒绝本次输入。运行身份、限额、取消令牌和 AgentContext 不参与改写。

use crate::v2::loop_runtime::{LOG_TARGET, LoopContext, LoopEngine};
use agent_runtime_contracts::execution_and_scheduling::{ErrorPhase, LoopErrorReason, StopReason};
use agent_runtime_contracts::services::execution_and_scheduling::events::{
    LoopPromptArgs, LoopPromptOutput, LoopPromptWaterfall,
};
use cordis_plugin_sdk::Event as _;
use std::time::Instant;

/// Loop 用户输入写入会话前发布的 waterfall。
///
/// 返回 `true` 表示继续执行；返回 `false` 表示输入被拒绝或处理失败，
/// 调用方必须停止本次 Run，且不能再写入用户输入。
impl LoopEngine {
    /// 写入会话前允许监听器替换输入，返回 false 时停止运行并跳过写入。
    pub(in crate::v2::loop_runtime) async fn run_prompt_waterfall(
        &self,
        ctx: &mut LoopContext,
    ) -> bool {
        let Some(plugin_ctx) = self.plugin_ctx.as_ref() else {
            return true;
        };

        let args = LoopPromptArgs {
            session_id: ctx.input.session_id.clone(),
            run_id: ctx.run_id().clone(),
            submission_id: ctx.input.submission_id.clone(),
            origin: ctx.input.origin.clone(),
            prompt: ctx.prompt().clone(),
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
            waterfall = LoopPromptWaterfall::NAME,
            run_id = %ctx.run_id(),
            "loop_waterfall_started"
        );

        let result = plugin_ctx
            .waterfall::<LoopPromptWaterfall, _, _>(args, |args| async move {
                Ok(LoopPromptOutput::Continue {
                    prompt: args.prompt,
                })
            })
            .await;

        match result {
            Ok(LoopPromptOutput::Continue { prompt }) => {
                ctx.set_prompt(prompt);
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
                    waterfall = LoopPromptWaterfall::NAME,
                    run_id = %ctx.run_id(),
                    elapsed_ms = started.elapsed().as_millis() as u64,
                    outcome = "continue",
                    "loop_waterfall_completed"
                );
                true
            }
            Ok(LoopPromptOutput::Abort { reason }) => {
                reject_prompt(ctx, reason);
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
                    waterfall = LoopPromptWaterfall::NAME,
                    run_id = %ctx.run_id(),
                    elapsed_ms = started.elapsed().as_millis() as u64,
                    outcome = "abort",
                    "loop_waterfall_completed"
                );
                false
            }
            Err(error) => {
                fail_prompt_waterfall(ctx, error.to_string());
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
                    waterfall = LoopPromptWaterfall::NAME,
                    run_id = %ctx.run_id(),
                    elapsed_ms = started.elapsed().as_millis() as u64,
                    outcome = "failed",
                    "loop_waterfall_failed"
                );
                false
            }
        }
    }
}

/// 记录监听器的主动拒绝，并按请求停止结束本次 Run。
///
/// 拒绝发生在输入写入会话之前，因此不写入用户消息，也不开启任何 Turn。
fn reject_prompt(ctx: &mut LoopContext, reason: Option<String>) {
    let message = reason.unwrap_or_else(|| PROMPT_ABORTED_MESSAGE.to_owned());
    ctx.record_error(ErrorPhase::LoopStart, LoopErrorReason::BeforeHook, message);
    ctx.stop(StopReason::Requested(PROMPT_ABORTED_MESSAGE.to_owned()));
}

/// 记录 waterfall 执行失败，并让本次 Run 以失败结束。
///
/// 回调失败不是业务拒绝，因此走 `fail()`，不把它包装成 Requested 停止。
fn fail_prompt_waterfall(ctx: &mut LoopContext, error: String) {
    ctx.record_error(ErrorPhase::LoopStart, LoopErrorReason::BeforeHook, error);
    ctx.fail();
}

/// 插件主动拒绝输入时写入报告和停止原因的固定说明。
const PROMPT_ABORTED_MESSAGE: &str = "loop prompt waterfall rejected the input";
