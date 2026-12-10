//! 构成分解（AR-ECOM-R04）：把消息块归到工具请求 / 工具结果 / 附件 / 对话，
//! 并折算重复文件读取可省的 token。
//!
//! 分解只产出观测口径：分类项各自归属，合计不等于总计（总计覆盖全部块）。

use context_management_contracts::session::MessageExt;
use std::collections::HashMap;

use context_management_contracts::context::{DuplicateFileRead, TokenStats};
use context_management_contracts::pending_deps::ToolUseId;
use context_management_contracts::session::{Message, MessageBlock};
use core_contracts::ModelRef;
use serde_json::Value;

use super::context_token_meter::ContextTokenMeter;

/// 重复读取统计的工具名与最小触发次数（AR-ECOM-R04）。
const READ_TOOL_NAME: &str = "Read";
const DUPLICATE_READ_MIN_COUNT: u32 = 2;
/// 统计口径里无法反查工具名的归类键。
const UNKNOWN_TOOL: &str = "unknown";

/// 分解过程的累积状态：避免把三个可变集合一路当参数传递。
#[derive(Default)]
struct Accumulator {
    stats: TokenStats,
    /// 工具调用 ID → 工具名：工具结果的归类依赖它。
    tool_names: HashMap<ToolUseId, String>,
    /// 文件路径 → (读取次数, 累计 token)。
    reads: HashMap<String, (u32, u64)>,
    /// 附件类型 → 累计 token：契约的 `TokenStats.attachments` 只记个数，明细口径单独累计。
    attachment_tokens: HashMap<String, u64>,
}

/// 按工具名汇总的调用 / 结果 token（`messageBreakdown.toolCallsByType` 一行）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToolTokensByName {
    /// 工具名。
    pub name: String,
    /// 该工具调用请求累计的 token。
    pub call_tokens: u64,
    /// 该工具结果累计的 token。
    pub result_tokens: u64,
}

/// 按附件类型汇总的 token（`messageBreakdown.attachmentsByType` 一行）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AttachmentTokensByName {
    /// 附件类型。
    pub name: String,
    /// 该类型附件累计的 token。
    pub tokens: u64,
}

/// `/context` 的按类型明细：与五个汇总值同源（同一批消息、同一套估算）。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BreakdownByType {
    /// 按工具名汇总的调用与结果 token。
    pub tool_calls: Vec<ToolTokensByName>,
    /// 按附件类型汇总的 token。
    pub attachments: Vec<AttachmentTokensByName>,
}

impl ContextTokenMeter {
    /// 消息构成分解：工具请求/结果按工具名聚合，人类/助手消息只算对话块，
    /// 附件按类型计数，重复读取按 `floor(total/count) × (count-1)` 折算可省 token。
    pub fn analyze_context(&self, model: &ModelRef, messages: &[Message]) -> TokenStats {
        self.accumulate(model, messages).stats
    }

    /// 按类型的明细：工具按名拆调用/结果，附件按类型拆 token。
    ///
    /// 与 [`Self::analyze_context`] 同一趟归类，只是把"按名字聚合的 token"这部分输出出来，
    /// 对应 `/context` 的 `messageBreakdown.toolCallsByType` 与 `attachmentsByType`。
    pub fn breakdown_by_type(&self, model: &ModelRef, messages: &[Message]) -> BreakdownByType {
        let accumulator = self.accumulate(model, messages);
        let mut names: Vec<&String> = accumulator
            .stats
            .tool_requests
            .keys()
            .chain(accumulator.stats.tool_results.keys())
            .collect();
        names.sort_unstable();
        names.dedup();
        let tool_calls = names
            .into_iter()
            .map(|name| ToolTokensByName {
                name: name.clone(),
                call_tokens: accumulator
                    .stats
                    .tool_requests
                    .get(name)
                    .copied()
                    .unwrap_or_default(),
                result_tokens: accumulator
                    .stats
                    .tool_results
                    .get(name)
                    .copied()
                    .unwrap_or_default(),
            })
            .collect();
        let mut attachments: Vec<AttachmentTokensByName> = accumulator
            .attachment_tokens
            .iter()
            .map(|(name, tokens)| AttachmentTokensByName {
                name: name.clone(),
                tokens: *tokens,
            })
            .collect();
        attachments.sort_by(|left, right| left.name.cmp(&right.name));
        BreakdownByType {
            tool_calls,
            attachments,
        }
    }

    /// 一趟遍历产出的归类结果：两个入口共用，避免口径分叉。
    fn accumulate(&self, model: &ModelRef, messages: &[Message]) -> Accumulator {
        let mut accumulator = Accumulator::default();
        for message in messages {
            self.accumulate_message(model, message, &mut accumulator);
        }
        Self::apply_duplicate_reads(&mut accumulator);
        accumulator
    }

    /// 单条消息的归属：先按块归类，再按消息类型累加对话，附件按提供方类型计数，最后累加总计。
    fn accumulate_message(
        &self,
        model: &ModelRef,
        message: &Message,
        accumulator: &mut Accumulator,
    ) {
        for block in message.blocks() {
            self.accumulate_block(model, block, accumulator);
        }
        match message {
            Message::User(_) => {
                accumulator.stats.human_messages += self.conversational_tokens(model, message);
            }
            Message::Assistant(_) => {
                accumulator.stats.assistant_messages += self.conversational_tokens(model, message);
            }
            Message::Attachment(body) | Message::Extension(body) => {
                *accumulator
                    .stats
                    .attachments
                    .entry(body.subtype.clone())
                    .or_default() += 1;
                *accumulator
                    .attachment_tokens
                    .entry(body.subtype.clone())
                    .or_default() += self.message_tokens(model, message);
            }
            Message::System(_)
            | Message::Tool(_)
            | Message::CompactBoundary(_)
            | Message::RevertBoundary(_) => {}
        }
        // 总计覆盖全部块（含附件）：分类项只覆盖各自归属，合计不等于总计。
        accumulator.stats.total += self.message_tokens(model, message);
    }

    /// 单块的归属：工具调用计入请求并按 ID 记住工具名，工具结果按工具名归并；
    /// 其余块只进总计。
    fn accumulate_block(
        &self,
        model: &ModelRef,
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
    fn conversational_tokens(&self, model: &ModelRef, message: &Message) -> u64 {
        message
            .blocks()
            .iter()
            .filter(|block| {
                matches!(
                    block,
                    MessageBlock::Text { text: _ } | MessageBlock::Thinking { thinking: _ }
                )
            })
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
