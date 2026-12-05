use super::{LoopContext, LoopEngine, git_bash};
use agent_runtime_contracts::execution_and_scheduling::ToolResult;
use model_access_contracts::inference::ContentBlock;

impl LoopEngine {
    pub(super) async fn tool_execution(&self, ctx: &mut LoopContext) {
        let mut results = Vec::with_capacity(ctx.current_turn.tool_calls.len());
        for block in &ctx.current_turn.tool_calls {
            let ContentBlock::ToolUse { name, input, .. } = block else {
                unreachable!("tool calls only contain ToolUse blocks");
            };
            let result = match name.as_str() {
                git_bash::NAME => git_bash::execute(input, &ctx.input.cancellation).await,
                _ => ToolResult::Rejected("unsupported tool".into()),
            };
            results.push(result);
        }
        let count = results.len() as u32;
        ctx.payload.turn.tool_results = results;
        ctx.current_turn.summary.usage.tool_calls = count;
        ctx.current_turn.summary.tools_submitted = count;
        ctx.report.usage.tool_calls = ctx.report.usage.tool_calls.saturating_add(count);
    }
}
