//! Loop 模块诊断日志的约定：统一的日志 target、当前轮次的摘要格式，以及模型分片日志的开关判定。

use super::LoopContext;
use model_access_contracts::inference::ContentBlock;
use std::fmt;

/// Agent Runtime 诊断事件的统一日志 target；宿主按它把 Loop 日志写入滚动文件。
pub const LOG_TARGET: &str = "codeagent_agent_runtime";

/// 控制模型分片日志的环境变量；取值为 `"0"` 时关闭分片日志，其余情况（含未设置）开启。
const MODEL_CHUNKS_SWITCH: &str = "CODEAGENT_DEBUG_MODEL_CHUNKS";

/// 读取环境变量，判断本次模型请求是否记录分片日志。
///
/// 每次模型请求读取一次环境变量，因此进程启动后修改变量会在下一次请求时生效。
pub(super) fn model_chunk_logging_enabled() -> bool {
    model_chunk_logging_enabled_for(std::env::var(MODEL_CHUNKS_SWITCH).as_deref())
}

/// 按环境变量的读取结果判断是否记录模型分片日志：只有读到 `"0"` 才表示关闭。
///
/// 判定与读取环境变量分开，使开关语义可以被直接验证，而不必修改进程环境。
fn model_chunk_logging_enabled_for(value: Result<&str, &std::env::VarError>) -> bool {
    value != Ok("0")
}

/// 当前轮次在日志中的摘要：只保留判断阶段进展所需的事实。
///
/// 模型请求和模型回复的正文体量很大，这里只记录它们的规模，不记录内容。
pub(super) struct TurnLog<'a> {
    /// 产生这份摘要的 Loop 上下文。
    pub(super) ctx: &'a LoopContext,
}

impl fmt::Display for TurnLog<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let turn = &self.ctx.current_turn;
        let request = turn.request.as_ref();
        let tools: Vec<&str> = turn
            .tool_calls
            .iter()
            .filter_map(|block| match block {
                ContentBlock::ToolUse { name, .. } => Some(name.as_str()),
                _ => None,
            })
            .collect();
        f.debug_struct("CurrentTurn")
            .field("summary", &turn.summary)
            .field(
                "request",
                &request.map(|request| (request.messages.len(), request.tools.len())),
            )
            .field("model_content_blocks", &turn.model_content.len())
            .field("tool_calls", &tools)
            .finish()
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/v2/loop_runtime/log.rs"]
mod tests;
