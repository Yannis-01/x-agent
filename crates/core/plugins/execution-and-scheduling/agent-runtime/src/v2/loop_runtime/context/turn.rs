//! 一轮执行的工作数据。

use crate::v2::loop_runtime::{model::types::LlmCall, tools::batch::ToolBatch};
use agent_runtime_contracts::execution_and_scheduling::TurnSummary;

/// 一轮执行的工作区：本轮小结随阶段填写，结算时整体移入运行记录。
#[derive(Default)]
pub(in crate::v2::loop_runtime) struct TurnContext {
    /// 本轮的小结，含轮次标识、用量、阶段记录、停止原因和错误。
    pub(in crate::v2::loop_runtime) summary: TurnSummary,
    /// 本轮的模型调用。
    pub(in crate::v2::loop_runtime) llm: LlmCall,
    /// 本轮模型返回的工具调用及其结果。
    pub(in crate::v2::loop_runtime) tools: ToolBatch,
}

/// 一轮结束时对是否继续作出的裁决。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::v2::loop_runtime) struct TurnDecision {
    /// 提出续推的扩展标识。
    pub(in crate::v2::loop_runtime) source: String,
    /// 续推的原因。
    pub(in crate::v2::loop_runtime) reason: String,
    /// 扩展是否要求继续。
    pub(in crate::v2::loop_runtime) requested: bool,
    /// 下一轮实际开启后才为真。
    pub(in crate::v2::loop_runtime) started_next_turn: bool,
}
