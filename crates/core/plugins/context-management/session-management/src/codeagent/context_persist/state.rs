//! 每会话替换状态：已见集合与替换记录，保 prompt 缓存稳定。
//!
//! `seen_ids` 与 `replacements` 必须**成对原子更新**（AR-TP-B03）：同一个方法同时写两处，
//! 避免并发读取方把已替换的候选误判成 fresh 造成缓存未命中。已有替换的候选经
//! [`ContentReplacementState::must_reapply`] 从内存 Map 零 I/O 重放字节一致的替换
//! （AR-TP-B05）。以 [`PERSISTED_OUTPUT_PREFIX`] 开头的内容是已压缩结果，经
//! [`ContentReplacementState::is_content_already_compacted`] 排除出预算候选。
//!
//! 本状态**不解析预览/占位文本**：重建只读转录里的显式
//! `ContentReplacementRecord`（AR-TP-R01）。
//!
//! # 无需动作
//!
//! NOTE(context-persist-state)：启动/恢复时没有独立事件——状态由
//! [`ContentReplacementState::from_view`] 从消息视图惰性重建（带 `<persisted-output>` 前缀的
//! 结果即本组件写出的替换块），重建即恢复，因此无需动作。若将来出现不落转录的替换类型、或
//! 替换记录不再能从消息视图完整还原，回看此处补事件接线。

use std::collections::{HashMap, HashSet};

use context_management_contracts::ToolCallId;
use context_management_contracts::context::context_persist::ContentReplacementRecord;
use context_management_contracts::session::{Message, MessageBlock, MessageExt};
use serde::{Deserialize, Serialize};

use super::persist::PERSISTED_OUTPUT_PREFIX;

/// 清除占位符文本：本组件只把它当判据使用、从不写入（写入方是 compact 子域，两边各自持有字面量，
/// 不引入对本组件之外的依赖）。
pub const CLEARED_MESSAGE_SENTINEL: &str = "[Old tool result content cleared]";

/// per 会话替换状态。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContentReplacementState {
    /// 状态所属会话。
    pub session_id: String,
    /// 已见 `tool_use_id` 集合（frozen 判定依据；与 replacements 成对原子更新，AR-TP-B03）。
    #[serde(default)]
    pub seen_ids: HashSet<ToolCallId>,
    /// 已替换记录：key=`tool_use_id`，value=替换后的预览块文本
    /// （`mustReapply` 零 I/O 字节一致重放的来源，AR-TP-B05）。
    #[serde(default)]
    pub replacements: HashMap<ToolCallId, String>,
    /// 清除标记哨兵文本（本组件不写入，只用于识别 compact 子域的占位符）。
    pub cleared_message_sentinel: String,
}

impl Default for ContentReplacementState {
    fn default() -> Self {
        Self {
            session_id: String::new(),
            seen_ids: HashSet::new(),
            replacements: HashMap::new(),
            cleared_message_sentinel: CLEARED_MESSAGE_SENTINEL.to_owned(),
        }
    }
}

impl ContentReplacementState {
    /// 新建一个空状态。
    pub fn new(session_id: impl Into<String>) -> Self {
        Self {
            session_id: session_id.into(),
            ..Self::default()
        }
    }

    /// 从消息视图重建替换状态（无 `session.restored` 事件时的惰性重建）。
    ///
    /// 视图里已经带 `<persisted-output>` 前缀的工具结果就是本组件写出的替换块：它们的
    /// `tool_use_id` 同时进 `seen_ids` 与 `replacements`（跨轮零 I/O 重放）；其余工具结果只冻结为
    /// `seen`。这样重启/恢复后不需要额外事件，也能保持预算候选的 frozen / fresh 分类。
    pub fn from_view(session_id: impl Into<String>, messages: &[Message]) -> Self {
        let mut state = Self::new(session_id);
        for message in messages {
            for block in message.blocks() {
                let MessageBlock::ToolResult {
                    tool_use_id,
                    content,
                    ..
                } = block
                else {
                    continue;
                };
                let text = content.as_str().unwrap_or_default();
                if Self::is_content_already_compacted(text) {
                    state.record_replacement(tool_use_id.clone(), text.to_owned());
                } else {
                    state.freeze(tool_use_id.clone());
                }
            }
        }
        state
    }

    /// 已有替换记录时返回替换文本（零 I/O 重放）；否则返回 `None`。
    pub fn must_reapply(&self, tool_use_id: &ToolCallId) -> Option<&str> {
        self.replacements.get(tool_use_id).map(String::as_str)
    }

    /// 该候选是否已见过（frozen 判定依据）。
    pub fn is_seen(&self, tool_use_id: &ToolCallId) -> bool {
        self.seen_ids.contains(tool_use_id)
    }

    /// 成对记录「已替换」：同时写 `seen_ids` 与 `replacements`。
    pub fn record_replacement(&mut self, tool_use_id: ToolCallId, replacement: String) {
        self.seen_ids.insert(tool_use_id.clone());
        self.replacements.insert(tool_use_id, replacement);
    }

    /// 只记「已见」不记替换（Infinity 豁免 / skipToolNames 的冻结，AR-TP-B05）。
    pub fn freeze(&mut self, tool_use_id: ToolCallId) {
        self.seen_ids.insert(tool_use_id);
    }

    /// 内容是否已是 `<persisted-output>` 预览块（已压缩，不再作为预算候选）。
    pub fn is_content_already_compacted(content: &str) -> bool {
        content.trim_start().starts_with(PERSISTED_OUTPUT_PREFIX)
    }

    /// 内容是否是 compact 子域写入的清除占位符。
    pub fn is_cleared_placeholder(&self, content: &str) -> bool {
        content.trim() == self.cleared_message_sentinel
    }

    /// 从转录的显式记录重建状态（AR-TP-R01）。
    ///
    /// - 候选 `tool_use_id` 全部进 `seen_ids`（空/缺失记录时即「全部候选冻结为 seen」，
    ///   不替换任何内容，缓存安全）；
    /// - `records` 中同时命中的 `tool_use_id` 写入 `replacements`，供跨轮零 I/O 重放；
    /// - `inherited_replacements` 是父级替换状态（subagent 恢复），只填充子记录未覆盖的候选
    ///   间隙，不覆盖子侧链自己的记录（AR-TP-R02）。
    pub fn reconstruct(
        session_id: impl Into<String>,
        candidate_ids: &[ToolCallId],
        records: &[ContentReplacementRecord],
        inherited_replacements: Option<&ContentReplacementState>,
    ) -> Self {
        let mut state = Self::new(session_id);
        for candidate in candidate_ids {
            state.seen_ids.insert(candidate.clone());
        }
        for record in records {
            if state.seen_ids.contains(&record.tool_use_id) {
                state
                    .replacements
                    .insert(record.tool_use_id.clone(), record.replacement.clone());
            }
        }
        if let Some(parent) = inherited_replacements {
            for candidate in candidate_ids {
                if state.replacements.contains_key(candidate) {
                    continue;
                }
                if let Some(replacement) = parent.must_reapply(candidate) {
                    state
                        .replacements
                        .insert(candidate.clone(), replacement.to_owned());
                }
            }
        }
        state
    }

    /// subagent 恢复重建（AR-TP-R02）：父级状态缺席时返回 `None`。
    pub fn reconstruct_for_subagent_resume(
        parent: Option<&ContentReplacementState>,
        session_id: impl Into<String>,
        candidate_ids: &[ToolCallId],
        records: &[ContentReplacementRecord],
    ) -> Option<Self> {
        let parent = parent?;
        Some(Self::reconstruct(
            session_id,
            candidate_ids,
            records,
            Some(parent),
        ))
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/codeagent/context_persist/state.rs"]
mod tests;
