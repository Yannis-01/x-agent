//! 恢复用的度量：会话规模、最后一轮的定位与一次裁剪的预算。响应式压缩据此判断压缩是否让
//! 会话变小，并把默认的压缩范围限定在最后一轮之前。

use context_management_contracts::session::{Message, MessageExt, MessageId};

/// 会话规模的字典序度量：先比压缩产物之外的真实消息数，再比压缩写入的摘要与边界数。
///
/// LLM 压缩提交后必须让它严格变小才算成功；没有变小的压缩视同没有成功，恢复继续
/// 下一步：再裁一段工具结果，或者把最后一轮也纳入压缩。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Footprint {
    /// 压缩产物之外的消息数。
    pub(crate) real: usize,
    /// 压缩写入的摘要与边界数。
    pub(crate) artifacts: usize,
}

impl Footprint {
    /// 会话的消息总数，含压缩产物。
    pub(crate) fn total(&self) -> usize {
        self.real + self.artifacts
    }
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

/// 最后一轮的起点：默认不压缩的第一条消息的标识。
///
/// 「最后一轮」是最后一次模型交互产生的消息，即最后一条助手消息和它后面的工具结果；
/// 用户提问之后还没有助手消息时，就是这条提问本身。没有用户与助手消息（只剩压缩产物）
/// 时返回 `None`。
pub(crate) fn current_round(messages: &[Message]) -> Option<MessageId> {
    match messages.last() {
        Some(message @ Message::User(_)) if !is_artifact(message) => {
            Some(message.head().id.clone())
        }
        _ => messages
            .iter()
            .rev()
            .find(|message| matches!(message, Message::Assistant(_)))
            .map(|message| message.head().id.clone()),
    }
}

/// 一次裁剪释放的预估 token 至少有这么多：窗口的两成不足时按它算，窗口未知时也按它算。
pub(crate) const MIN_TRIM_TOKENS: u64 = 50_000_u64;
/// 一次裁剪释放的预估 token 占上下文窗口的比例（百分数）。
const TRIM_WINDOW_PERCENT: u64 = 20_u64;

/// 一次裁剪的预估 token 预算：上下文窗口的两成，至少 [`MIN_TRIM_TOKENS`]。
pub(crate) fn trim_budget(context_window: Option<u32>) -> u64 {
    context_window.map_or(MIN_TRIM_TOKENS, |window| {
        (u64::from(window) * TRIM_WINDOW_PERCENT / 100_u64).max(MIN_TRIM_TOKENS)
    })
}

#[cfg(test)]
#[path = "../../../tests/unit/codeagent/compact_reactive/footprint.rs"]
mod tests;
