//! 构成分解（AR-ECOM-R04）：把消息块归到工具请求 / 工具结果 / 附件 / 对话，
//! 并折算重复文件读取可省的 token。
//!
//! 分解只产出观测口径：分类项各自归属，合计不等于总计（总计覆盖全部块）。

use std::collections::HashMap;

use context_management_contracts::session_management::context::{DuplicateFileRead, TokenStats};
use context_management_contracts::session_management::pending_deps::ModelId;
use context_management_contracts::session_management::pending_deps::ToolUseId;
use context_management_contracts::session_management::session::{
    Message, MessageBlock, MessageRole,
};
use serde_json::Value;

use super::context_token_meter::ContextTokenMeter;

/// 重复读取统计的工具名与最小触发次数（AR-ECOM-R04）。
const READ_TOOL_NAME: &str = "Read";
const DUPLICATE_READ_MIN_COUNT: u32 = 2;
/// 统计口径里无法反查工具名 / 附件类型的归类键。
const UNKNOWN_TOOL: &str = "unknown";
const UNKNOWN_ATTACHMENT: &str = "unknown";

/// 分解过程的累积状态：避免把三个可变集合一路当参数传递。
#[derive(Default)]
struct Accumulator {
    stats: TokenStats,
    /// 工具调用 ID → 工具名：工具结果的归类依赖它。
    tool_names: HashMap<ToolUseId, String>,
    /// 文件路径 → (读取次数, 累计 token)。
    reads: HashMap<String, (u32, u64)>,
}

impl ContextTokenMeter {
    /// 消息构成分解：工具请求/结果按工具名聚合，人类/助手消息只算对话块，
    /// 附件按类型计数，重复读取按 `floor(total/count) × (count-1)` 折算可省 token。
    pub fn analyze_context(&self, model: &ModelId, messages: &[Message]) -> TokenStats {
        let mut accumulator = Accumulator::default();
        for message in messages {
            self.accumulate_message(model, message, &mut accumulator);
        }
        Self::apply_duplicate_reads(&mut accumulator);
        accumulator.stats
    }

    /// 单条消息的归属：先按块归类，再按角色累加对话、最后累加总计。
    fn accumulate_message(
        &self,
        model: &ModelId,
        message: &Message,
        accumulator: &mut Accumulator,
    ) {
        for block in &message.content {
            self.accumulate_block(model, block, accumulator);
        }
        match message.role {
            MessageRole::User => {
                accumulator.stats.human_messages += self.conversational_tokens(model, message);
            }
            MessageRole::Assistant => {
                accumulator.stats.assistant_messages += self.conversational_tokens(model, message);
            }
            MessageRole::System | MessageRole::Tool => {}
        }
        // 总计覆盖全部块（含附件块）：分类项只覆盖各自归属，合计不等于总计。
        accumulator.stats.total += self.message_tokens(model, message);
    }

    /// 单块的归属：工具调用计入请求并按 ID 记住工具名，工具结果按工具名归并，
    /// 附件按类型计数；其余块只进总计。
    fn accumulate_block(
        &self,
        model: &ModelId,
        block: &MessageBlock,
        accumulator: &mut Accumulator,
    ) {
        match block {
            MessageBlock::ToolUse { id, name, input } => {
                let tokens = self.block_tokens(model, block);
                *accumulator
                    .stats
                    .tool_requests
                    .entry(name.clone())
                    .or_default() += tokens;
                accumulator.tool_names.insert(id.clone(), name.clone());
                Self::record_read(name, input, tokens, &mut accumulator.reads);
            }
            MessageBlock::ToolResult { tool_use_id, .. } => {
                let tokens = self.block_tokens(model, block);
                let name = accumulator
                    .tool_names
                    .get(tool_use_id)
                    .cloned()
                    .unwrap_or_else(|| UNKNOWN_TOOL.to_owned());
                *accumulator.stats.tool_results.entry(name).or_default() += tokens;
            }
            MessageBlock::Attachment(value) => {
                let kind = value
                    .get("type")
                    .and_then(Value::as_str)
                    .unwrap_or(UNKNOWN_ATTACHMENT);
                *accumulator
                    .stats
                    .attachments
                    .entry(kind.to_owned())
                    .or_default() += 1;
            }
            _ => {}
        }
    }

    /// 重复读取折算：`count` 次读取里有 `count-1` 次可省，单次可省按均值取。
    fn apply_duplicate_reads(accumulator: &mut Accumulator) {
        for (path, (count, tokens)) in accumulator.reads.drain() {
            if count >= DUPLICATE_READ_MIN_COUNT {
                accumulator.stats.duplicate_file_reads.insert(
                    path,
                    DuplicateFileRead {
                        count,
                        tokens: tokens / u64::from(count) * (u64::from(count) - 1),
                    },
                );
            }
        }
    }

    /// 对话块（文本 / 思考）的计数：人类与助手消息分项只算这部分，工具与附件另计。
    fn conversational_tokens(&self, model: &ModelId, message: &Message) -> u64 {
        message
            .content
            .iter()
            .filter(|block| matches!(block, MessageBlock::Text(_) | MessageBlock::Thinking(_)))
            .map(|block| self.block_tokens(model, block))
            .sum()
    }

    /// 记录一次文件读取，供重复读取统计使用。
    fn record_read(
        name: &str,
        input: &Value,
        tokens: u64,
        reads: &mut HashMap<String, (u32, u64)>,
    ) {
        if name != READ_TOOL_NAME {
            return;
        }
        let Some(path) = input.get("file_path").and_then(Value::as_str) else {
            return;
        };
        let entry = reads.entry(path.to_owned()).or_default();
        entry.0 += 1;
        entry.1 += tokens;
    }
}
