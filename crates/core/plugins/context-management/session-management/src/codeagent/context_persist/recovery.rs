//! 超限恢复用的裁剪：按预估 token 预算把工具结果从旧到新落盘，消息里只留引用。
//!
//! 响应式压缩在压缩之前调用：先处理当前轮以前的历史结果，压缩失败或停滞后再处理当前轮里
//! 较早的结果。一次裁剪的量有上限（预估 token 预算），不会一次把所有历史都裁掉；每次重试
//! 之前会话都确实变小，持续超限时恢复在有限步内结束。
//!
//! 可以裁剪两类结果：长文本结果（整条正文换成引用）和结果块数组里的图片（每张图片换成一条
//! 引用，同一结果里的文本块与顺序保留）。引用不带预览：恢复之后紧接着就要压缩。

use std::collections::BTreeMap;

use base64::Engine as _;
use context_management_contracts::ToolCallId;
use context_management_contracts::context::context_persist::PersistToolResultError;
use context_management_contracts::session::{Message, MessageBlock, MessageExt, MessageId};
use core_contracts::SessionId;
use serde_json::{Value, json};

use super::LOG_TARGET;
use super::media;
use super::persist::ContextPersist;
use super::persist::{
    PERSISTED_OUTPUT_PREFIX, build_persisted_image_reference, build_persisted_reference,
};
use super::preview::utf16_len;
use super::turn::{ToolResultCandidate, store_result, tool_names, write_back};
use crate::codeagent::context_token_meter::estimation::{
    OPAQUE_MEDIA_TOKENS, estimate_token_count_local,
};

/// 超限恢复时值得落盘的文本结果至少要有这么长：比替换后的引用还短的结果落盘后不会让
/// 上下文变小。
pub const RECOVERY_MIN_TEXT_UNITS: usize = 256_usize;

/// 一条可裁剪的结果。
#[derive(Clone, Debug, PartialEq, Eq)]
enum RecoveryItem {
    /// 长文本结果：整条正文换成引用。
    Text {
        candidate: ToolResultCandidate,
        tokens: u64,
    },
    /// 结果块数组里的图片：块下标与预估 token。
    Images {
        tool_use_id: ToolCallId,
        indexes: Vec<usize>,
        tokens: u64,
    },
}

/// 一条消息里本次要落盘的内容。
#[derive(Default)]
struct Selection<'a> {
    texts: Vec<&'a ToolResultCandidate>,
    /// `(工具调用标识, 图片块下标)`。
    images: Vec<(&'a ToolCallId, &'a [usize])>,
    tokens: u64,
}

impl<'a> Selection<'a> {
    /// 其中属于某个工具调用的部分。
    fn for_tool(&self, tool_use_id: &ToolCallId) -> Selection<'a> {
        Selection {
            texts: self
                .texts
                .iter()
                .copied()
                .filter(|candidate| candidate.tool_use_id == *tool_use_id)
                .collect(),
            images: self
                .images
                .iter()
                .filter(|(id, _)| *id == tool_use_id)
                .copied()
                .collect(),
            tokens: 0_u64,
        }
    }
}

impl ContextPersist {
    /// 超限恢复用的裁剪：把尚未落盘的工具结果从旧到新落盘，直到释放的预估 token 达到预算，
    /// 返回落盘的结果与图片条数。
    ///
    /// # 参数
    /// - `session_id`：目标会话。
    /// - `before`：只处理这条消息之前的结果，用来把当前轮排除在外；`None` 表示直到视图末尾。
    /// - `keep_recent`：最近的这么多条含工具结果的消息保持原样。
    /// - `budget_tokens`：本次最多释放的预估 token；单条结果超出预算时仍然落盘，保证有进展。
    ///
    /// 已落盘的结果和短于 [`RECOVERY_MIN_TEXT_UNITS`] 的文本结果跳过。单条消息落盘或写回失败只记
    /// 诊断并保留原文，继续处理后面的消息。
    pub async fn persist_for_recovery(
        &self,
        session_id: &SessionId,
        before: Option<&MessageId>,
        keep_recent: usize,
        budget_tokens: u64,
    ) -> u32 {
        let Some(session) = self.session_service() else {
            return 0_u32;
        };
        let view = match session.api.get_session_messages(session_id, None) {
            Ok(view) => view,
            Err(error) => {
                tracing::warn!(
                    target: LOG_TARGET,
                    session_id = %session_id,
                    error = ?error,
                    "context_persist_recovery_view_unavailable"
                );
                return 0_u32;
            }
        };
        self.ensure_state(session_id.as_str(), &view.messages);
        let items = recovery_items(&view.messages);
        let eligible = eligible_indexes(&view.messages, &items, before, keep_recent);
        let mut freed = 0_u64;
        let mut persisted = 0_u32;
        for index in eligible {
            if freed >= budget_tokens {
                break;
            }
            let (Some(items), Some(message)) = (items.get(&index), view.messages.get(index)) else {
                continue;
            };
            let selection = select(items, budget_tokens - freed);
            let count = self
                .persist_recovery_message(session_id, message, &selection)
                .await
                .unwrap_or(0_u32);
            persisted += count;
            freed += selection.tokens;
        }
        persisted
    }

    /// 把一条消息里选中的文本结果与图片落盘，并用替换后的消息覆盖它；两者写回同一条消息。
    async fn persist_recovery_message(
        &self,
        session_id: &SessionId,
        message: &Message,
        selection: &Selection<'_>,
    ) -> Result<u32, PersistToolResultError> {
        let media = self.media_for_write(session_id)?;
        let Some(session) = self.session_service() else {
            return Ok(0_u32);
        };
        let mut replacement = message.clone();
        let mut persisted = 0_u32;
        let Some(conversation) = replacement.conversation_mut() else {
            return Ok(0_u32);
        };
        for block in conversation.content.iter_mut() {
            let MessageBlock::ToolResult {
                tool_use_id,
                content,
                ..
            } = block
            else {
                continue;
            };
            let batch = selection.for_tool(tool_use_id);
            persisted += self
                .replace_selected(session_id, media.as_ref(), tool_use_id, content, &batch)
                .await?;
        }
        if persisted == 0_u32 {
            return Ok(0_u32);
        }
        write_back(&session, session_id, replacement).await?;
        Ok(persisted)
    }

    /// 在一个工具结果里落盘选中的文本正文与图片块，就地换成引用。
    async fn replace_selected(
        &self,
        session_id: &SessionId,
        media: &context_management_contracts::session::service::SessionMediaService,
        tool_use_id: &ToolCallId,
        content: &mut Value,
        selection: &Selection<'_>,
    ) -> Result<u32, PersistToolResultError> {
        let mut replaced = 0_u32;
        if let Some(candidate) = selection.texts.first() {
            let display = store_result(media, session_id, candidate.text.as_bytes()).await?;
            *content = Value::String(build_persisted_reference(
                &display,
                utf16_len(&candidate.text),
            ));
            replaced += 1_u32;
            self.with_state_mut(session_id.as_str(), |state| {
                state.record_replacement(tool_use_id.clone(), content_text(content));
            });
        }
        for (_, indexes) in &selection.images {
            replaced += replace_images(session_id, media, content, indexes).await?;
        }
        Ok(replaced)
    }
}

/// 扫描可裁剪的结果，按所在消息分组（键是消息在视图里的下标）。
fn recovery_items(messages: &[Message]) -> BTreeMap<usize, Vec<RecoveryItem>> {
    let names = tool_names(messages);
    messages
        .iter()
        .enumerate()
        .map(|(index, message)| (index, recovery_items_of(message, &names)))
        .filter(|(_, items)| !items.is_empty())
        .collect()
}

/// 一条消息里的可裁剪结果：长文本结果，以及结果块数组里尚未替换的图片。
fn recovery_items_of(message: &Message, names: &BTreeMap<ToolCallId, String>) -> Vec<RecoveryItem> {
    message
        .blocks()
        .iter()
        .filter_map(|block| match block {
            MessageBlock::ToolResult {
                tool_use_id,
                content: Value::String(text),
                ..
            } => text_item(message, tool_use_id, text, names),
            MessageBlock::ToolResult {
                tool_use_id,
                content: Value::Array(blocks),
                ..
            } => image_item(tool_use_id, blocks),
            _ => None,
        })
        .collect()
}

/// 长文本结果：已落盘的与短于 [`RECOVERY_MIN_TEXT_UNITS`] 的不裁。
fn text_item(
    message: &Message,
    tool_use_id: &ToolCallId,
    text: &str,
    names: &BTreeMap<ToolCallId, String>,
) -> Option<RecoveryItem> {
    if text.trim_start().starts_with(PERSISTED_OUTPUT_PREFIX)
        || utf16_len(text) <= RECOVERY_MIN_TEXT_UNITS
    {
        return None;
    }
    Some(RecoveryItem::Text {
        candidate: ToolResultCandidate {
            message_id: message.head().id.clone(),
            tool_use_id: tool_use_id.clone(),
            tool_name: names.get(tool_use_id).cloned().unwrap_or_default(),
            text: text.to_owned(),
        },
        tokens: estimate_token_count_local(text, None),
    })
}

/// 图片结果：数组里带 base64 数据的 image 块，预估 token 与上下文估算的口径一致。
fn image_item(tool_use_id: &ToolCallId, blocks: &[Value]) -> Option<RecoveryItem> {
    let indexes: Vec<usize> = blocks
        .iter()
        .enumerate()
        .filter(|(_, block)| image_source(block).is_some())
        .map(|(index, _)| index)
        .collect();
    let count = indexes.len();
    (count > 0).then(|| RecoveryItem::Images {
        tool_use_id: tool_use_id.clone(),
        indexes,
        tokens: OPAQUE_MEDIA_TOKENS * count as u64,
    })
}

/// image 块的 base64 数据与媒体类型；不是带数据的图片时返回 `None`。
fn image_source(block: &Value) -> Option<(&str, &str)> {
    let source = block.get("source")?;
    let data = source.get("data")?.as_str()?;
    let mime = source
        .get("media_type")
        .and_then(Value::as_str)
        .unwrap_or("unknown");
    Some((data, mime))
}

/// 参与本次裁剪的消息下标：`before` 之前，且不在最近 `keep_recent` 条含结果的消息里。
fn eligible_indexes(
    messages: &[Message],
    items: &BTreeMap<usize, Vec<RecoveryItem>>,
    before: Option<&MessageId>,
    keep_recent: usize,
) -> Vec<usize> {
    let limit = before.and_then(|id| messages.iter().position(|message| &message.head().id == id));
    let total = items.len();
    items
        .keys()
        .enumerate()
        .filter(|(ordinal, index)| {
            limit.is_none_or(|limit| **index < limit) && ordinal + keep_recent < total
        })
        .map(|(_, index)| *index)
        .collect()
}

/// 从一条消息的结果里按顺序选取，直到释放的预估 token 达到剩余预算；至少选第一条。
fn select<'a>(items: &'a [RecoveryItem], remaining: u64) -> Selection<'a> {
    let mut selection = Selection::default();
    for item in items {
        if selection.tokens > 0 && selection.tokens >= remaining {
            break;
        }
        match item {
            RecoveryItem::Text { candidate, tokens } => {
                selection.tokens += *tokens;
                selection.texts.push(candidate);
            }
            RecoveryItem::Images {
                tool_use_id,
                indexes,
                tokens,
            } => {
                selection.tokens += *tokens;
                selection.images.push((tool_use_id, indexes));
            }
        }
    }
    selection
}

/// 把结果块数组里选中的图片落盘，每张换成一条引用；同一结果里的文本块与顺序保留。
async fn replace_images(
    session_id: &SessionId,
    media: &context_management_contracts::session::service::SessionMediaService,
    content: &mut Value,
    indexes: &[usize],
) -> Result<u32, PersistToolResultError> {
    let Value::Array(blocks) = content else {
        return Ok(0_u32);
    };
    let mut replaced = 0_u32;
    for &index in indexes {
        let Some(block) = blocks.get_mut(index) else {
            continue;
        };
        let Some((data, mime)) = image_source(block) else {
            continue;
        };
        let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(data) else {
            tracing::warn!(
                target: LOG_TARGET,
                session_id = %session_id,
                "context_persist_recovery_image_undecodable"
            );
            continue;
        };
        let path = media::store_image(media, session_id, &bytes).await?;
        let display = media::absolute_path(media, session_id, path.0.as_str())
            .await
            .map(|path| path.to_string_lossy().into_owned())
            .unwrap_or_else(|_| path.0.as_str().to_owned());
        *block = json!({
            "type": "text",
            "text": build_persisted_image_reference(mime, bytes.len(), &display),
        });
        replaced += 1_u32;
    }
    Ok(replaced)
}

/// 内容的文本副本（记录到替换状态）。
fn content_text(content: &Value) -> String {
    content.as_str().unwrap_or_default().to_owned()
}

#[cfg(test)]
#[path = "../../../tests/unit/codeagent/context_persist/recovery.rs"]
mod tests;
