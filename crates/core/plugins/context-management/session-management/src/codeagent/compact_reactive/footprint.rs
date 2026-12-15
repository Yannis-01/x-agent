//! 会话规模与当前轮的定位：响应式压缩据此判断压缩是否让会话变小，并把压缩范围限定在
//! 当前轮以前。

use context_management_contracts::session::{Message, MessageExt, MessageId};

/// 会话规模的字典序度量：先比压缩产物之外的真实消息数，再比压缩写入的摘要与边界数。
///
/// LLM 压缩提交后必须让它严格变小才算有进展；没有变小的压缩记为停滞，之后的恢复只靠
/// 把工具结果落盘为预览。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Footprint {
    /// 压缩产物之外的消息数。
    pub(crate) real: usize,
    /// 压缩写入的摘要与边界数。
    pub(crate) artifacts: usize,
}

/// 统计会话规模。
pub(crate) fn footprint(messages: &[Message]) -> Footprint {
    let artifacts = messages
        .iter()
        .filter(|message| is_artifact(message))
        .count();
    Footprint {
        real: messages.len() - artifacts,
        artifacts,
    }
}

/// 压缩产物：压缩边界，或带 `isCompactSummary` 标记的摘要消息。
pub(crate) fn is_artifact(message: &Message) -> bool {
    let is_summary = message
        .head()
        .meta
        .get("isCompactSummary")
        .and_then(serde_json::Value::as_bool)
        == Some(true);
    is_summary || matches!(message, Message::CompactBoundary(_))
}

/// 当前轮的起点：最后一条用户消息（摘要不算）；没有用户消息时返回 `None`。
///
/// 压缩摘要只替换这条消息之前的内容，当前轮里的消息全部保留。
pub(crate) fn current_turn(messages: &[Message]) -> Option<MessageId> {
    messages
        .iter()
        .rposition(|message| matches!(message, Message::User(_)) && !is_artifact(message))
        .map(|index| messages[index].head().id.clone())
}

#[cfg(test)]
#[path = "../../../tests/unit/codeagent/compact_reactive/footprint.rs"]
mod tests;
