use super::{
    LoopContext, LoopEngine,
    part_events_invoke::{ToolPartLocation, emit_part_updated},
    part_snapshot::{PartIdentity, now_ms, tool_completed, tool_failed},
    session_append_invoke::{append_tool_results, session_service},
};
use agent_runtime_contracts::execution_and_scheduling::{LoopErrorReason, ToolResult};
use model_access_contracts::inference::ContentBlock;

impl LoopEngine {
    /// 执行本轮模型返回的工具调用，结果按调用顺序归集。
    ///
    /// 所有调用结束后，把每个工具结果写入会话。写入失败记为工具阶段的错误：
    /// 工具本身已经执行完，但会话里缺少结果，所以本轮按失败结算。
    pub(super) async fn tool_execution(
        &self,
        ctx: &mut LoopContext,
    ) -> Result<(), (LoopErrorReason, String)> {
        let mut results = Vec::with_capacity(ctx.current_turn.tool_calls.len());
        for block in &ctx.current_turn.tool_calls {
            let ContentBlock::ToolUse {
                id, name, input, ..
            } = block
            else {
                unreachable!("tool calls only contain ToolUse blocks");
            };
            let result = self.execute_tool(ctx, id, name, input).await;
            self.publish_tool_state(ctx, id, name, input, &result);
            results.push(result);
        }
        let count = results.len() as u32;
        ctx.payload.turn.tool_results = results;
        ctx.current_turn.summary.usage.tool_calls = count;
        ctx.current_turn.summary.tools_submitted = count;
        ctx.report.usage.tool_calls = ctx.report.usage.tool_calls.saturating_add(count);

        // 没有宿主上下文时没有会话服务，工具结果只留在本次运行内。
        let Some(plugin_ctx) = self.plugin_ctx.as_ref() else {
            return Ok(());
        };
        let sessions = session_service(plugin_ctx)?;
        append_tool_results(
            sessions.as_ref(),
            &ctx.input.session_id,
            &ctx.current_turn.tool_calls,
            &ctx.payload.turn.tool_results,
        )
        .await
        .map_err(|error| (LoopErrorReason::HandlerFailed, error))
    }

    /// 工具执行结束时更新它的内容块：客户端在模型输出工具调用时只收到运行中的状态，
    /// 没有终态时会把这次调用显示为已取消。找不到对应的内容块时没有可更新的目标，什么也不发。
    fn publish_tool_state(
        &self,
        ctx: &LoopContext,
        id: &str,
        name: &str,
        input: &serde_json::Value,
        result: &ToolResult,
    ) {
        let Some(plugin_ctx) = self.plugin_ctx.as_ref() else {
            return;
        };
        let Some(location) = ctx.tool_parts.get(id).cloned() else {
            return;
        };
        let ToolPartLocation {
            session_id,
            message_id,
            part_id,
            started_at_ms,
        } = location;
        let identity = PartIdentity {
            session_id,
            message_id,
            part_id,
        };
        let ended_at_ms = now_ms();
        let part = match result {
            ToolResult::Completed(output) => {
                tool_completed(&identity, id, name, input, output, started_at_ms, ended_at_ms)
            }
            ToolResult::Cancelled => {
                tool_failed(&identity, id, name, input, "operation was cancelled", started_at_ms, ended_at_ms)
            }
            ToolResult::Failed(error) | ToolResult::Rejected(error) => {
                tool_failed(&identity, id, name, input, error, started_at_ms, ended_at_ms)
            }
            ToolResult::Skipped | ToolResult::OutcomeUnknown => return,
        };
        let _ = emit_part_updated(plugin_ctx, &identity.session_id, part);
    }
}
