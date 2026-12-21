//! 工具结果在会话和后续模型请求中的文字表示。

use agent_runtime_contracts::execution_and_scheduling::ToolResult;

/// 已取消的工具调用写入会话、交给模型的固定说明。
///
/// 后半句提示模型：工具可能已经做了一部分（例如文件写了一半），结果未知。
const CANCELLED_RESULT_TEXT: &str =
    "The tool call was cancelled by the user before it completed. Any partial effects are unknown.";

/// 把工具结果转成可以交给模型、也可以写入会话的文字。
/// 结果带文字时原样返回；取消按 [`CANCELLED_RESULT_TEXT`] 返回，跳过和结果未知按固定说明返回。
pub(in crate::v2::loop_runtime) fn result_text(result: &ToolResult) -> &str {
    match result {
        ToolResult::Completed(data) => &data.content,
        ToolResult::Failed { detail, .. } | ToolResult::Rejected { reason: detail, .. } => detail,
        ToolResult::Cancelled => CANCELLED_RESULT_TEXT,
        ToolResult::Skipped => "tool call skipped",
        ToolResult::OutcomeUnknown => "tool outcome unknown",
    }
}
