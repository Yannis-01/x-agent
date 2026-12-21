//! Loop 运行策略。

use agent_runtime_contracts::execution_and_scheduling::LoopInput;

/// 模型和工具调用共用运行输入里的后台策略，未声明时默认允许转入后台。
pub(in crate::v2::loop_runtime) fn allow_background(input: &LoopInput) -> bool {
    input
        .agent_context
        .presenter
        .tool_policy
        .as_ref()
        .and_then(|policy| policy.allow_background)
        .unwrap_or(true)
}
