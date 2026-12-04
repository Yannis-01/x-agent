//! 工具执行阶段的临时默认实现；接入真实工具插件后替换。

use super::{LoopContext, LoopEngine};
use agent_runtime_contracts::execution_and_scheduling::ToolResult;

/// 临时默认实现返回给模型的工具结果正文。
const PLACEHOLDER_RESULT: &str = "tool call return";

impl LoopEngine {
    /// 为本轮的每个工具调用生成一个固定内容的成功结果，不调用任何工具服务。
    pub(super) async fn tool_execution(&self, ctx: &mut LoopContext) {
        let count = ctx.current_turn.tool_calls.len() as u32;
        ctx.payload.turn.tool_results = ctx
            .current_turn
            .tool_calls
            .iter()
            .map(|_| ToolResult::Completed(PLACEHOLDER_RESULT.to_owned()))
            .collect();
        ctx.current_turn.summary.usage.tool_calls = count;
        ctx.current_turn.summary.tools_submitted = count;
        ctx.report.usage.tool_calls = ctx.report.usage.tool_calls.saturating_add(count);
    }
}
