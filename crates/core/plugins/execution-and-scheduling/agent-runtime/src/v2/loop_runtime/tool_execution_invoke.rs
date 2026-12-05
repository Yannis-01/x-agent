use super::{
    LoopContext, LoopEngine,
    session_append_invoke::{append_tool_results, session_service},
};
use agent_runtime_contracts::execution_and_scheduling::LoopErrorReason;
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
}
