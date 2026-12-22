//! 恢复用的裁剪：把最后一轮以前的工具结果换成占位文本，不落盘。
//!
//! 响应式压缩在每次压缩之前调用：先处理最后一轮以前的历史结果，压缩没有成功时再裁一段。
//! 一次裁剪的量有上限（预估 token 预算），从旧到新裁；最近的几组结果与最后一轮保持原样。

use context_management_contracts::session::service::SessionService;
use context_management_contracts::session::{
    Message, MessageBlock, MessageExt, MessageId, MessageRange,
};
use core_contracts::SessionId;
use serde_json::Value;

use super::reactive::LOG_TARGET;
use crate::codeagent::context_token_meter::estimation::{
    OPAQUE_MEDIA_TOKENS, estimate_token_count_local,
};

/// 工具结果被裁剪后留在会话里的占位文本。
pub const TRIMMED_RESULT_PLACEHOLDER: &str = "[Tool result removed by history trimming]";
/// 短于这个长度（UTF-16 单元）且不带图片的结果不裁：换成占位文本省不出多少上下文。
const MIN_TRIM_UNITS: usize = 256_usize;

/// 一次裁剪的结果。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct TrimReport {
    /// 换成占位文本的结果条数。
    pub results: u32,
    /// 其中带图片的结果条数。
    pub images: u32,
    /// 被替换内容的预估 token。
    pub freed_tokens: u64,
}

impl TrimReport {
    /// 计入一条写回成功的消息。
    fn absorb(&mut self, selection: &Selection) {
        self.results += 1_u32;
        self.images += selection.images;
        self.freed_tokens += selection.tokens;
    }
}

/// 一条选中要写回的消息，以及它被替换内容的统计。
#[derive(Clone, Debug)]
pub(crate) struct Selection {
    /// 工具结果已换成占位文本的消息。
    pub message: Message,
    /// 被替换内容的预估 token。
    pub tokens: u64,
    /// 被替换内容里的图片数。
    pub images: u32,
}

/// 一次裁剪选中的消息。
#[derive(Clone, Debug)]
pub(crate) struct Trimmed {
    /// 要写回的消息，从旧到新。
    pub selections: Vec<Selection>,
}

/// 一条工具结果内容的规模。
#[derive(Clone, Copy, Default)]
struct Scale {
    /// 文本长度（UTF-16 单元）。
    units: usize,
    /// 预估 token。
    tokens: u64,
    /// 图片数。
    images: u32,
}

impl Scale {
    /// 累计一段文本。
    fn add_text(&mut self, piece: &str) {
        self.units += piece.encode_utf16().count();
        self.tokens += estimate_token_count_local(piece, None);
    }

    /// 累计另一条结果内容的规模。
    fn merge(&mut self, other: &Self) {
        self.units += other.units;
        self.tokens += other.tokens;
        self.images += other.images;
    }
}

/// 统计一条工具结果内容的规模：文本结果按整条正文计，结果块数组里的文本块与图片分别计入。
fn scale(content: &Value) -> Scale {
    let mut scale = Scale::default();
    match content {
        Value::String(text) => scale.add_text(text),
        Value::Array(blocks) => blocks.iter().for_each(|block| {
            match block.get("type").and_then(Value::as_str) {
                Some("text") => block
                    .get("text")
                    .and_then(Value::as_str)
                    .map(|text| scale.add_text(text)),
                Some("image") => {
                    scale.images += 1_u32;
                    scale.tokens += OPAQUE_MEDIA_TOKENS;
                    None
                }
                _ => None,
            };
        }),
        _ => {}
    }
    scale
}

/// 一条结果是否值得裁：已换成占位文本的不裁，短文本且不带图片的不裁。
fn trimmable(content: &Value) -> Option<Scale> {
    if content == &Value::String(TRIMMED_RESULT_PLACEHOLDER.to_owned()) {
        return None;
    }
    let scale = scale(content);
    (scale.images > 0_u32 || scale.units > MIN_TRIM_UNITS).then_some(scale)
}

/// 一条消息里可裁结果的规模合计；没有可裁的结果时返回 `None`。
fn trimmable_results(message: &Message) -> Option<Scale> {
    let total = message
        .blocks()
        .iter()
        .filter_map(|block| match block {
            MessageBlock::ToolResult { content, .. } => trimmable(content),
            _ => None,
        })
        .fold(Scale::default(), |mut total, scale| {
            total.merge(&scale);
            total
        });
    (total.tokens > 0_u64).then_some(total)
}

/// 把消息里的工具结果换成占位文本，其余内容不变。
fn placeholder_message(message: &Message) -> Message {
    let mut replacement = message.clone();
    for block in replacement
        .conversation_mut()
        .into_iter()
        .flat_map(|body| body.content.iter_mut())
    {
        if let MessageBlock::ToolResult { content, .. } = block {
            *content = Value::String(TRIMMED_RESULT_PLACEHOLDER.to_owned());
        }
    }
    replacement
}

/// 选出本次要裁的结果：`before` 这条消息之前、最近的 `keep_recent` 条含可裁结果的消息
/// 以外，从旧到新，直到被替换内容的预估 token 达到 `budget_tokens`（至少选一条）。
/// 没有可裁的结果时返回 `None`。
pub(crate) fn select_trim(
    messages: &[Message],
    before: Option<&MessageId>,
    keep_recent: usize,
    budget_tokens: u64,
) -> Option<Trimmed> {
    let limit = before.and_then(|id| messages.iter().position(|message| &message.head().id == id));
    let candidates: Vec<usize> = messages
        .iter()
        .enumerate()
        .filter(|(index, _)| limit.is_none_or(|limit| *index < limit))
        .filter(|(_, message)| trimmable_results(message).is_some())
        .map(|(index, _)| index)
        .collect();
    let first = candidates.len().checked_sub(keep_recent)?;
    let mut freed = 0_u64;
    let mut selections = Vec::new();
    for index in &candidates[..first] {
        let scale = trimmable_results(&messages[*index])?;
        selections.push(Selection {
            message: placeholder_message(&messages[*index]),
            tokens: scale.tokens,
            images: scale.images,
        });
        freed += scale.tokens;
        if freed >= budget_tokens {
            break;
        }
    }
    (!selections.is_empty()).then_some(Trimmed { selections })
}

/// 把选中的消息逐条写回会话；单条写回失败时记警告并保留原文。
/// 返回实际裁剪的统计。
pub(crate) async fn apply_trim(
    session: &SessionService,
    session_id: &SessionId,
    trimmed: &Trimmed,
) -> TrimReport {
    let mut report = TrimReport::default();
    for selection in &trimmed.selections {
        let id = selection.message.head().id.clone();
        let range = MessageRange {
            start: id.clone(),
            end: id,
        };
        let written = session
            .api
            .replace_message(session_id, range, vec![selection.message.clone()], None)
            .await;
        match written {
            Ok(_) => report.absorb(selection),
            Err(_) => {
                agent_telemetry::event!(
                    Warn,
                    "compact_reactive_trim_write_failed",
                    session_id = &session_id,
                );
                tracing::warn!(
                    target: LOG_TARGET,
                    session_id = %session_id,
                    "compact_reactive_trim_write_failed"
                )
            }
        }
    }
    report
}

#[cfg(test)]
#[path = "../../../tests/unit/codeagent/compact_reactive/trim.rs"]
mod tests;
