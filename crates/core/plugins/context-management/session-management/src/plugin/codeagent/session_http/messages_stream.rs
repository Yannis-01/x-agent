//! `/message` 默认查询的流式渲染：按槽位快照从 mmap 消息存储逐条解码并分块写出 JSON。

use std::collections::HashMap;
use std::io::{self, Write};

use agent_plugin_http::ApiError;
use axum::body::{Body, Bytes};
use axum::http::header::CONTENT_TYPE;
use axum::response::{IntoResponse, Response};
use configuration_and_feature_flags_contracts::services::SettingsProvider;
use context_management_contracts::session::MessageExt;
use context_management_contracts::session::service::SessionService;
use context_management_contracts::session::{ConversationMessage, Message, MessageBlock};
use context_management_contracts::transcript::service::TranscriptService;
use core_contracts::SessionId;
use serde_json::Value;

use crate::codeagent::compact::COMPACT_SUMMARY_PREFIX;
use crate::codeagent::session::Session;
use crate::codeagent::session::message_store::{MessageStoreError, SlotId};
use crate::codeagent::session::queries::MessageStreamSnapshot;
use crate::codeagent::session::view;
use crate::codeagent::session::{display, pre_compact};
use crate::plugin::codeagent::session_view::{check_session_id, session_error};

/// 读取会话消息。会话未登记（例如进程重启后尚未加载，或已被关闭）时先从转录恢复：
/// 它仍出现在会话列表与详情里，消息不应因此读不到。没有可恢复的转录时仍是 404。
///
/// `parentSessionId` 给出时按「该父会话目录下的子代理会话」精确打开：父会话不对应或转录不存在
/// 就是 404；缺省时与变更前完全一致（按会话 ID 定位，含全局扫描兜底）。
///
/// `showPreCompactMessages`（默认 `true`）决定展示消息从哪来：打开时按展示视角读转录全量
/// （压缩不执行消息替换，压缩前的消息也在），关闭时直接用会话的模型视图（压缩后的列表）；
/// 环境变量 `CODEAGENT3_DISABLE_PRECOMPACT_SKIP` 为真值时强制按前者。
pub(super) async fn messages(
    sessions: &SessionService,
    local_sessions: &Session,
    transcripts: &TranscriptService,
    settings: Option<&SettingsProvider>,
    session_id: String,
    parent_session_id: Option<String>,
    page: Option<PageQuery>,
) -> Result<Response, ApiError> {
    check_session_id(&session_id)?;
    let session_id = SessionId::from(session_id);
    // 父会话断言同样是会话 ID：形状非法按 400，不拿它去拼路径。
    let parent_session_id = match parent_session_id {
        Some(parent) => {
            check_session_id(&parent)?;
            Some(SessionId::from(parent))
        }
        None => None,
    };
    // 槽位快照：只复制槽位引用与共享分页存储句柄，不克隆消息正文。
    let snapshot = local_sessions
        .message_stream_snapshot(&session_id, parent_session_id.as_ref())
        .await
        .map_err(session_error)?;
    // 仅当存在 compact 边界且开启了展示压缩前消息时，走现有展示视角回退（临时物化）。
    if snapshot.has_compact_boundary() {
        let directory = sessions.api.get_cwd(&session_id).ok();
        if pre_compact::show_pre_compact_messages(settings, directory.as_deref()).await {
            let mut view = sessions
                .api
                .get_session_messages(&session_id, None)
                .map_err(session_error)?;
            let messages = display_messages(
                sessions,
                transcripts,
                settings,
                &session_id,
                parent_session_id.as_ref(),
                std::mem::take(&mut view.messages),
            )
            .await;
            if let Some(page) = page {
                let mut data = super::render_session(session_id.as_str(), &messages);
                if page.role_user {
                    data.retain(|entry| entry["info"]["role"] == "user");
                }
                let (data, previous, next) =
                    super::paginate(data, page.limit, page.cursor.clone())?;
                let bytes = serde_json::to_vec(&serde_json::json!({
                    "data": data,
                    "cursor": { "previous": previous, "next": next }
                }))
                .map_err(|_| ApiError::internal("session messages response failed"))?;
                return Ok((
                    [(axum::http::header::CONTENT_TYPE, "application/json")],
                    bytes,
                )
                    .into_response());
            }
            let bytes = render_response(session_id.as_str(), &messages)?;
            return Ok((
                [(axum::http::header::CONTENT_TYPE, "application/json")],
                bytes,
            )
                .into_response());
        }
    }
    if let Some(page) = page {
        return super::page::streaming_page_response(session_id.to_string(), snapshot, page).await;
    }
    Ok(streaming_response(session_id.to_string(), snapshot))
}

/// 分页/角色过滤查询参数（流式快路径使用；默认全量查询为 `None`）。
pub(super) struct PageQuery {
    pub role_user: bool,
    pub limit: Option<usize>,
    pub cursor: Option<super::Cursor>,
}

/// `/message` 要展示的消息列表。
///
/// 会话没压缩过时展示与模型视图完全一致，省掉一次转录读；压缩过且 `showPreCompactMessages`
/// 打开时按展示视角重读转录（压缩不执行消息替换），压缩前的消息因此也在。读失败按模型视图
/// 降级——展示少一段，但不会凭空多出模型上下文里没有的消息。
async fn display_messages(
    sessions: &SessionService,
    transcripts: &TranscriptService,
    settings: Option<&SettingsProvider>,
    session_id: &SessionId,
    parent_session_id: Option<&SessionId>,
    model_view: Vec<Message>,
) -> Vec<Message> {
    let has_boundary = model_view
        .iter()
        .any(|message| matches!(message, Message::CompactBoundary(_)));
    if !has_boundary {
        return model_view;
    }
    let directory = sessions.api.get_cwd(session_id).ok();
    if !pre_compact::show_pre_compact_messages(settings, directory.as_deref()).await {
        return model_view;
    }
    match display::pre_compact_messages(transcripts, session_id, parent_session_id).await {
        Ok(messages) if !messages.is_empty() => messages,
        Ok(_) => model_view,
        Err(error) => {
            agent_telemetry::event!(
                Warn,
                "session_display_messages_read_failed",
                session_id = session_id.as_str(),
            );
            tracing::warn!(
                target: "codeagent_session",
                session_id = session_id.as_str(),
                error = ?error,
                "session_display_messages_read_failed"
            );
            model_view
        }
    }
}

/// 写 JSON 字节的目标：完整响应缓冲或固定 chunk 的流式 Writer。
pub(super) trait JsonSink: Write {
    fn push_byte(&mut self, byte: u8);
    fn push_bytes(&mut self, bytes: &[u8]);
}

impl JsonSink for Vec<u8> {
    fn push_byte(&mut self, byte: u8) {
        Vec::push(self, byte);
    }

    fn push_bytes(&mut self, bytes: &[u8]) {
        Vec::extend_from_slice(self, bytes);
    }
}

/// 固定 chunk 的写出器：缓冲达到 chunk 大小即调用回调发送；回调失败记录 ApiError。
pub(super) struct ChunkWriter<'a> {
    buffer: Vec<u8>,
    chunk_size: usize,
    emit: &'a mut dyn FnMut(&mut Vec<u8>) -> Result<(), ApiError>,
    error: Option<ApiError>,
}

impl<'a> ChunkWriter<'a> {
    pub(super) fn new(
        chunk_size: usize,
        emit: &'a mut dyn FnMut(&mut Vec<u8>) -> Result<(), ApiError>,
    ) -> Self {
        Self {
            buffer: Vec::with_capacity(chunk_size),
            chunk_size: chunk_size.max(1),
            emit,
            error: None,
        }
    }

    pub(super) fn take_error(&mut self) -> Option<ApiError> {
        self.error.take()
    }

    fn emit_buffer(&mut self) -> io::Result<()> {
        if self.buffer.is_empty() {
            return Ok(());
        }
        let mut chunk = std::mem::take(&mut self.buffer);
        let result = (self.emit)(&mut chunk);
        if chunk.capacity() == 0 {
            chunk = Vec::with_capacity(self.chunk_size);
        } else {
            chunk.clear();
        }
        self.buffer = chunk;
        match result {
            Ok(()) => Ok(()),
            Err(error) => {
                self.error = Some(error);
                Err(io::Error::other("chunk emit failed"))
            }
        }
    }
}

impl Write for ChunkWriter<'_> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if self.error.is_some() {
            return Err(io::Error::other("chunk emit failed"));
        }
        self.buffer.extend_from_slice(buf);
        if self.buffer.len() >= self.chunk_size {
            self.emit_buffer()?;
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.emit_buffer()
    }
}

impl JsonSink for ChunkWriter<'_> {
    fn push_byte(&mut self, byte: u8) {
        if self.error.is_some() {
            return;
        }
        self.buffer.push(byte);
        if self.buffer.len() >= self.chunk_size {
            let _ = self.emit_buffer();
        }
    }

    fn push_bytes(&mut self, bytes: &[u8]) {
        if self.error.is_some() {
            return;
        }
        self.buffer.extend_from_slice(bytes);
        if self.buffer.len() >= self.chunk_size {
            let _ = self.emit_buffer();
        }
    }
}

pub(super) fn store_api_error(error: MessageStoreError) -> ApiError {
    ApiError::internal(error.to_string())
}

/// 渲染整个 `/message` 响应体（`{"data":[...],"cursor":{...}}`）。
pub(super) fn render_response(session_id: &str, messages: &[Message]) -> Result<Vec<u8>, ApiError> {
    // 工具结果在后续消息里，先按调用 ID 建索引，供工具 part 合并成完成或失败状态。
    let mut results: HashMap<&str, (&Message, &MessageBlock)> = HashMap::new();
    for message in messages {
        for block in message.blocks() {
            if let MessageBlock::ToolResult { tool_use_id, .. } = block {
                results.insert(tool_use_id.as_str(), (message, block));
            }
        }
    }
    let parents = assistant_parents(messages);

    // 可见条目按 `info.id`（消息头的 id）分组：同一 id 的多个转录条目合并为一条。
    let mut order: Vec<usize> = Vec::new();
    let mut group_of: HashMap<&str, usize> = HashMap::new();
    let mut extras: HashMap<usize, Vec<usize>> = HashMap::new();
    let mut attachments: HashMap<usize, Vec<Value>> = HashMap::new();
    for (index, message) in messages.iter().enumerate() {
        if message.head().is_mute {
            continue;
        }
        match message {
            // system 消息和两个边界没有对应的线上结构，整条跳过。
            Message::System(_) | Message::CompactBoundary(_) | Message::RevertBoundary(_) => {
                continue;
            }
            // 附件和扩展消息的片段由消息上的片段类型和元数据按固定规则得到；没有片段类型、或者
            // 得到的片段不合法时整条不输出，消息里保存的元数据不对外暴露。
            Message::Attachment(body) | Message::Extension(body) => {
                let Some(parts) = view::attachment_parts(session_id, body) else {
                    continue;
                };
                attachments.insert(index, parts);
            }
            _ => {}
        }
        let id = message.head().id.0.as_str();
        match group_of.get(id) {
            Some(&group) => extras.entry(group).or_default().push(index),
            None => {
                group_of.insert(id, order.len());
                order.push(index);
            }
        }
    }

    let mut out: Vec<u8> = Vec::with_capacity(messages.len().saturating_mul(256));
    out.push_bytes(b"{\"data\":[");
    for (position, &first_index) in order.iter().enumerate() {
        if position > 0 {
            out.push_byte(b',');
        }
        let first = &messages[first_index];
        let extra = extras.get(&position).map(Vec::as_slice).unwrap_or(&[]);
        let group_messages: Vec<&Message> = std::iter::once(first_index)
            .chain(extra.iter().copied())
            .map(|index| &messages[index])
            .collect();
        let last = *group_messages.last().expect("group has first message");
        let id = last.head().id.0.as_str();
        let created = created_millis(&first.head().timestamp);
        let parent_id = parents.get(id).copied();
        write_merged_entry(
            &mut out,
            session_id,
            id,
            created,
            &group_messages,
            &results,
            parent_id,
        )?;
    }
    out.push_bytes(b"],\"cursor\":{\"previous\":null,\"next\":null}}");
    Ok(out)
}

/// 流式渲染：先按消息 id 哈希找出重复组（仅重复组保存槽位列表），输出时按页缓存逐条加载消息、
/// 写 chunk 后立即释放，不构造全量消息列表/完整响应缓冲。
pub(super) fn render_stream(
    session_id: &str,
    snapshot: &MessageStreamSnapshot,
    emit: &mut dyn FnMut(&mut Vec<u8>) -> Result<(), ApiError>,
) -> Result<(), ApiError> {
    const TRUST_DUPLICATE_GROUP: usize = 16;
    // 工具结果只加载标志位为 tool_result 的槽位。
    let result_slots: Vec<SlotId> = snapshot
        .slots()
        .iter()
        .copied()
        .filter(|slot| {
            snapshot
                .slot_meta(*slot)
                .is_some_and(|meta| meta.flags.has_tool_result())
        })
        .collect();
    let result_messages = snapshot.load_many(&result_slots).map_err(store_api_error)?;
    let mut results: HashMap<&str, (&Message, &MessageBlock)> = HashMap::new();
    for message in &result_messages {
        for block in message.blocks() {
            if let MessageBlock::ToolResult { tool_use_id, .. } = block {
                results.insert(tool_use_id.as_str(), (message, block));
            }
        }
    }

    // 第一遍：找出出现多次的 message id 哈希（哈希碰撞也进入重复集合，后续精确校验/分组）。
    let mut hashes: Vec<u64> = Vec::with_capacity(snapshot.slots().len());
    for &slot in snapshot.slots() {
        let Some(meta) = snapshot.slot_meta(slot) else {
            continue;
        };
        if meta.flags.is_mute() || meta.flags.skip_display() {
            continue;
        }
        hashes.push(meta.message_id_hash);
    }
    hashes.sort_unstable();
    let mut duplicate_hashes: std::collections::HashSet<u64> = std::collections::HashSet::new();
    let mut index = 0usize;
    while index < hashes.len() {
        let hash = hashes[index];
        let mut next = index + 1;
        while next < hashes.len() && hashes[next] == hash {
            next += 1;
        }
        if next - index > 1 {
            duplicate_hashes.insert(hash);
        }
        index = next;
    }
    drop(hashes);

    struct DuplicateGroup {
        slots: Vec<SlotId>,
        first_slot: SlotId,
        parent_slot: Option<SlotId>,
        next_in_bucket: Option<usize>,
    }
    let mut groups: Vec<DuplicateGroup> = Vec::new();
    let mut buckets: HashMap<u64, usize> = HashMap::new();
    let mut last_user_side: Option<SlotId> = None;
    if !duplicate_hashes.is_empty() {
        for &slot in snapshot.slots() {
            let Some(meta) = snapshot.slot_meta(slot) else {
                continue;
            };
            if meta.flags.is_mute() || meta.flags.skip_display() {
                continue;
            }
            if meta.flags.is_attachment() {
                let message = snapshot.load(slot).map_err(store_api_error)?;
                let (Message::Attachment(body) | Message::Extension(body)) = &message else {
                    continue;
                };
                if view::attachment_parts(session_id, body).is_none() {
                    continue;
                }
            }
            let hash = meta.message_id_hash;
            let is_assistant = meta.flags.is_assistant();
            if duplicate_hashes.contains(&hash) {
                let mut matched = None;
                let mut cursor = buckets.get(&hash).copied();
                let mut all_large = true;
                let mut candidate_groups = Vec::new();
                while let Some(group_index) = cursor {
                    candidate_groups.push(group_index);
                    if groups[group_index].slots.len() < TRUST_DUPLICATE_GROUP {
                        all_large = false;
                    }
                    cursor = groups[group_index].next_in_bucket;
                }
                if let Some(&first_group) = candidate_groups.first() {
                    if all_large {
                        matched = Some(first_group);
                    } else {
                        let current = snapshot.load(slot).map_err(store_api_error)?;
                        for &group_index in &candidate_groups {
                            let last_slot = *groups[group_index]
                                .slots
                                .last()
                                .expect("duplicate group has slot");
                            let candidate = snapshot.load(last_slot).map_err(store_api_error)?;
                            if candidate.head().id == current.head().id {
                                matched = Some(group_index);
                                break;
                            }
                        }
                    }
                }
                let group_index = match matched {
                    Some(group_index) => {
                        let group = &mut groups[group_index];
                        group.slots.push(slot);
                        if is_assistant {
                            group.parent_slot = last_user_side;
                        }
                        group_index
                    }
                    None => {
                        let group_index = groups.len();
                        let previous_head = buckets.insert(hash, group_index);
                        groups.push(DuplicateGroup {
                            slots: vec![slot],
                            first_slot: slot,
                            parent_slot: if is_assistant { last_user_side } else { None },
                            next_in_bucket: previous_head,
                        });
                        group_index
                    }
                };
                debug_assert!(group_index < groups.len());
            }
            if meta.flags.is_user_side() {
                last_user_side = Some(slot);
            }
        }
    }
    drop(buckets);

    let mut writer = ChunkWriter::new(256 * 1024, emit);
    writer.push_bytes(b"{\"data\":[");
    let mut first_entry = true;
    let mut next_group = 0usize;
    let mut last_user_side_slot: Option<SlotId> = None;
    for &slot in snapshot.slots() {
        let Some(meta) = snapshot.slot_meta(slot) else {
            continue;
        };
        if meta.flags.is_mute() || meta.flags.skip_display() {
            continue;
        }
        if meta.flags.is_attachment() {
            let message = snapshot.load(slot).map_err(store_api_error)?;
            let (Message::Attachment(body) | Message::Extension(body)) = &message else {
                continue;
            };
            if view::attachment_parts(session_id, body).is_none() {
                continue;
            }
        }
        let group_at_slot = next_group < groups.len() && groups[next_group].first_slot == slot;
        if group_at_slot {
            let group = &groups[next_group];
            next_group += 1;
            let first_message = snapshot.load(group.first_slot).map_err(store_api_error)?;
            let created = created_millis(&first_message.head().timestamp);
            drop(first_message);
            let last_slot = *group.slots.last().expect("duplicate group has slot");
            let last_message = snapshot.load(last_slot).map_err(store_api_error)?;
            let id = last_message.head().id.0.clone();
            let parent_id = match group.parent_slot {
                Some(parent_slot) => {
                    let parent = snapshot.load(parent_slot).map_err(store_api_error)?;
                    Some(parent.head().id.0.clone())
                }
                None => None,
            };
            if !first_entry {
                writer.push_byte(b',');
            }
            first_entry = false;
            // 早期分块可能只在首块记录模型身份，末块只记录用量和结束原因；合并后从整组解析。
            let mut identity: Option<(String, String)> = None;
            for &member_slot in &group.slots {
                let member = snapshot.load(member_slot).map_err(store_api_error)?;
                let model = member
                    .head()
                    .meta
                    .get("modelId")
                    .and_then(serde_json::Value::as_str)
                    .filter(|v| !v.is_empty())
                    .map(str::to_owned);
                let provider = member
                    .head()
                    .meta
                    .get("providerId")
                    .and_then(serde_json::Value::as_str)
                    .filter(|v| !v.is_empty())
                    .map(str::to_owned);
                if model.is_some() || provider.is_some() {
                    identity = Some((model.unwrap_or_default(), provider.unwrap_or_default()));
                    break;
                }
            }
            write_info_with_identity(
                &mut writer,
                session_id,
                &id,
                created,
                &last_message,
                parent_id.as_deref(),
                identity.as_ref().map(|(m, p)| (m.as_str(), p.as_str())),
            )?;
            if let Some(error) = writer.take_error() {
                return Err(error);
            }
            writer.push_bytes(b",\"parts\":[");
            let mut first_part = true;
            let mut part_index = 0_u64;
            for &member_slot in &group.slots {
                let message = snapshot.load(member_slot).map_err(store_api_error)?;
                let compact = is_compact_summary(&message);
                write_message_parts(
                    &mut writer,
                    session_id,
                    &id,
                    &mut part_index,
                    &mut first_part,
                    &message,
                    compact,
                    &results,
                )?;
                if let Some(error) = writer.take_error() {
                    return Err(error);
                }
            }
            writer.push_bytes(b"]}");
        } else if !duplicate_hashes.contains(&meta.message_id_hash) {
            // 非重复组：仅当该槽位不属于任何重复组时按单条消息输出。
            {
                let message = snapshot.load(slot).map_err(store_api_error)?;
                let id = message.head().id.0.clone();
                let created = created_millis(&message.head().timestamp);
                let parent_id = if meta.flags.is_assistant() {
                    match last_user_side_slot {
                        Some(parent_slot) => {
                            let parent = snapshot.load(parent_slot).map_err(store_api_error)?;
                            Some(parent.head().id.0.clone())
                        }
                        None => None,
                    }
                } else {
                    None
                };
                if !first_entry {
                    writer.push_byte(b',');
                }
                first_entry = false;
                write_info(
                    &mut writer,
                    session_id,
                    &id,
                    created,
                    &message,
                    parent_id.as_deref(),
                )?;
                if let Some(error) = writer.take_error() {
                    return Err(error);
                }
                writer.push_bytes(b",\"parts\":[");
                let mut first_part = true;
                let mut part_index = 0_u64;
                let compact = is_compact_summary(&message);
                write_message_parts(
                    &mut writer,
                    session_id,
                    &id,
                    &mut part_index,
                    &mut first_part,
                    &message,
                    compact,
                    &results,
                )?;
                if let Some(error) = writer.take_error() {
                    return Err(error);
                }
                writer.push_bytes(b"]}");
            }
        }
        if meta.flags.is_user_side() {
            last_user_side_slot = Some(slot);
        }
    }
    writer.push_bytes(b"],\"cursor\":{\"previous\":null,\"next\":null}}");
    if let Some(error) = writer.take_error() {
        return Err(error);
    }
    writer
        .flush()
        .map_err(|_| ApiError::internal("session messages response failed"))?;
    if let Some(error) = writer.take_error() {
        return Err(error);
    }
    Ok(())
}

/// 写一条消息的全部可见 part（同一消息 id 的多个转录条目共用）。
#[allow(clippy::too_many_arguments)]
pub(super) fn write_message_parts<W: JsonSink>(
    out: &mut W,
    session_id: &str,
    id: &str,
    part_index: &mut u64,
    first_part: &mut bool,
    message: &Message,
    compact: bool,
    results: &HashMap<&str, (&Message, &MessageBlock)>,
) -> Result<(), ApiError> {
    if let Message::Attachment(body) | Message::Extension(body) = message {
        let Some(parts) = view::attachment_parts(session_id, body) else {
            return Ok(());
        };
        for part in parts {
            if !*first_part {
                out.push_byte(b',');
            }
            *first_part = false;
            let mut part = part;
            part["id"] = Value::String(format!("{id}-{part_index}"));
            serde_json::to_writer(&mut *out, &part)
                .map_err(|_| ApiError::internal("session messages response failed"))?;
            *part_index += 1;
        }
        return Ok(());
    }
    let message_created = created_millis(&message.head().timestamp);
    for (block_index, block) in message.blocks().iter().enumerate() {
        match block {
            MessageBlock::Text { text } => {
                let text = if compact {
                    text.strip_prefix(COMPACT_SUMMARY_PREFIX).unwrap_or(text)
                } else {
                    text.as_str()
                };
                if !*first_part {
                    out.push_byte(b',');
                }
                *first_part = false;
                write_text_part(out, session_id, id, *part_index, text);
                *part_index += 1;
            }
            MessageBlock::Thinking { .. } | MessageBlock::ToolUse { .. } => {
                let Some(mut part) =
                    part_json(session_id, id, block_index, block, results, message_created)
                else {
                    continue;
                };
                if !*first_part {
                    out.push_byte(b',');
                }
                *first_part = false;
                part["id"] = Value::String(format!("{id}-{part_index}"));
                serde_json::to_writer(&mut *out, &part)
                    .map_err(|_| ApiError::internal("session messages response failed"))?;
                *part_index += 1;
            }
            MessageBlock::ToolResult { .. }
            | MessageBlock::Image { .. }
            | MessageBlock::Document { .. } => {}
        }
    }
    Ok(())
}

/// HTTP 流式响应：后台阻塞任务渲染 chunk，经有界 channel 交给 axum Body。
const STREAM_CHUNK_BYTES: usize = 256 * 1024;

/// 响应分块由渲染线程分配、HTTP 连接线程释放：用可回收 owner 把缓冲归还池，避免跨线程
/// 反复分配/释放大块内存造成进程堆高水位上涨。
struct RecycledChunk {
    bytes: Vec<u8>,
    recycle: Option<tokio::sync::mpsc::Sender<Vec<u8>>>,
}

impl AsRef<[u8]> for RecycledChunk {
    fn as_ref(&self) -> &[u8] {
        &self.bytes
    }
}

impl Drop for RecycledChunk {
    fn drop(&mut self) {
        if let Some(recycle) = self.recycle.take() {
            let bytes = std::mem::take(&mut self.bytes);
            let _ = recycle.try_send(bytes);
        }
    }
}

pub(super) fn streaming_response(session_id: String, snapshot: MessageStreamSnapshot) -> Response {
    let (sender, receiver) = tokio::sync::mpsc::channel::<Result<Bytes, io::Error>>(4);
    let (recycle_sender, mut recycle_receiver) = tokio::sync::mpsc::channel::<Vec<u8>>(8);
    tokio::task::spawn_blocking(move || {
        let mut emit = |buffer: &mut Vec<u8>| -> Result<(), ApiError> {
            let bytes = std::mem::take(buffer);
            let owner = RecycledChunk {
                bytes,
                recycle: Some(recycle_sender.clone()),
            };
            let chunk = Bytes::from_owner(owner);
            let result = sender
                .blocking_send(Ok(chunk))
                .map_err(|_| ApiError::internal("session messages client disconnected"));
            *buffer = recycle_receiver
                .try_recv()
                .unwrap_or_else(|_| Vec::with_capacity(STREAM_CHUNK_BYTES));
            result
        };
        if let Err(error) = render_stream(&session_id, &snapshot, &mut emit) {
            let _ = sender.blocking_send(Err(io::Error::other(format!("{error:?}"))));
        }
    });
    let stream = futures_util::stream::unfold(receiver, |mut receiver| async move {
        receiver.recv().await.map(|item| (item, receiver))
    });
    Response::builder()
        .header(CONTENT_TYPE, "application/json")
        .body(Body::from_stream(stream))
        .unwrap_or_else(|_| Response::new(Body::empty()))
}

/// 写出一条合并后的消息：`info` 取最后写入条目的字段、时间取最早条目，`parts` 按写入顺序串接。
fn write_merged_entry<W: JsonSink>(
    out: &mut W,
    session_id: &str,
    id: &str,
    created: f64,
    messages: &[&Message],
    results: &HashMap<&str, (&Message, &MessageBlock)>,
    parent_id: Option<&str>,
) -> Result<(), ApiError> {
    let last = *messages.last().expect("merged entry has messages");
    // 早期分块可能只在首块记录模型身份，末块只记录用量和结束原因；合并后从整组解析。
    let pick = |key: &str| {
        messages.iter().find_map(|m| {
            m.head()
                .meta
                .get(key)
                .and_then(serde_json::Value::as_str)
                .filter(|v| !v.is_empty())
        })
    };
    let identity = pick("modelId").map(|model| (model, pick("providerId").unwrap_or("")));
    write_info_with_identity(out, session_id, id, created, last, parent_id, identity)?;
    out.push_bytes(b",\"parts\":[");
    let mut first_part = true;
    let mut part_index = 0_u64;
    for message in messages {
        if let Message::Attachment(body) | Message::Extension(body) = message {
            let Some(parts) = view::attachment_parts(session_id, body) else {
                continue;
            };
            for part in parts {
                if !first_part {
                    out.push_byte(b',');
                }
                first_part = false;
                let mut part = part;
                part["id"] = Value::String(format!("{id}-{part_index}"));
                serde_json::to_writer(&mut *out, &part)
                    .map_err(|_| ApiError::internal("session messages response failed"))?;
                part_index += 1;
            }
            continue;
        }
        let message_created = created_millis(&message.head().timestamp);
        let compact = is_compact_summary(message);
        for (block_index, block) in message.blocks().iter().enumerate() {
            match block {
                MessageBlock::Text { text } => {
                    // 压缩摘要在会话里带内部前缀；线上正文与 SSE/v2 响应保持逐字一致。
                    let text = if compact {
                        text.strip_prefix(COMPACT_SUMMARY_PREFIX).unwrap_or(text)
                    } else {
                        text.as_str()
                    };
                    if !first_part {
                        out.push_byte(b',');
                    }
                    first_part = false;
                    write_text_part(out, session_id, id, part_index, text);
                    part_index += 1;
                }
                MessageBlock::Thinking { .. } | MessageBlock::ToolUse { .. } => {
                    let Some(mut part) =
                        part_json(session_id, id, block_index, block, results, message_created)
                    else {
                        continue;
                    };
                    if !first_part {
                        out.push_byte(b',');
                    }
                    first_part = false;
                    part["id"] = Value::String(format!("{id}-{part_index}"));
                    serde_json::to_writer(&mut *out, &part)
                        .map_err(|_| ApiError::internal("session messages response failed"))?;
                    part_index += 1;
                }
                // 工具结果已经并入对应的 tool part，图片/文档没有对应的线上结构：
                // 不输出 part（也不占 part 编号）。
                MessageBlock::ToolResult { .. }
                | MessageBlock::Image { .. }
                | MessageBlock::Document { .. } => {}
            }
        }
    }
    out.push_bytes(b"]}");
    Ok(())
}

/// 写出 `{"info": {...},` 前缀（`parts` 由调用方继续写）。
pub(super) fn write_info<W: JsonSink>(
    out: &mut W,
    session_id: &str,
    id: &str,
    created: f64,
    message: &Message,
    parent_id: Option<&str>,
) -> Result<(), ApiError> {
    write_info_with_identity(out, session_id, id, created, message, parent_id, None)
}

/// `identity`：合并多条同标识消息时，模型身份可能只记在首块上；调用方从整组解析后传入。
fn write_info_with_identity<W: JsonSink>(
    out: &mut W,
    session_id: &str,
    id: &str,
    created: f64,
    message: &Message,
    parent_id: Option<&str>,
    identity: Option<(&str, &str)>,
) -> Result<(), ApiError> {
    out.push_bytes(b"{\"info\":{\"id\":");
    write_json_str(out, id);
    out.push_bytes(b",\"sessionID\":");
    write_json_str(out, session_id);
    match message {
        Message::Assistant(body) => {
            out.push_bytes(b",\"role\":\"assistant\",\"time\":{\"created\":");
            write_f64(out, created);
            out.push_byte(b'}');
            if let Some(parent) = parent_id {
                out.push_bytes(b",\"parentID\":");
                write_json_str(out, parent);
            }
            // 转录把模型身份放在消息头 meta；快速路径此前没有投影，历史回复会丢失模型信息。
            let (model_override, provider_override) = match identity {
                Some((model, provider)) => (Some(model), Some(provider)),
                None => (None, None),
            };
            for (key, field, override_value) in [
                ("modelId", "modelID", model_override),
                ("providerId", "providerID", provider_override),
            ] {
                if let Some(id) = override_value.or_else(|| {
                    message
                        .head()
                        .meta
                        .get(key)
                        .and_then(serde_json::Value::as_str)
                        .filter(|id| !id.is_empty())
                }) {
                    out.push_byte(b',');
                    write_json_str(out, field);
                    out.push_byte(b':');
                    write_json_str(out, id);
                }
            }
            if let Some(usage) = body.usage {
                out.push_bytes(b",\"tokens\":{\"input\":");
                write_u64(out, usage.input_tokens);
                out.push_bytes(b",\"output\":");
                write_u64(out, usage.output_tokens);
                out.push_bytes(b",\"cacheWrite\":");
                write_u64(out, usage.cache_creation_input_tokens);
                out.push_bytes(b",\"cacheRead\":");
                write_u64(out, usage.cache_read_input_tokens);
                out.push_byte(b'}');
            }
            if body.is_api_error {
                out.push_bytes(b",\"error\":{\"message\":");
                write_json_str(out, &text_of(message));
                out.push_byte(b'}');
            }
            if let Some(finish) = finish_of(body) {
                out.push_bytes(b",\"finish\":");
                write_json_str(out, finish);
            }
        }
        // user / tool / attachment / extension 都归入线上的 user 片段；模型、接入方与代理标识留空。
        _ => {
            out.push_bytes(b",\"role\":\"user\",\"time\":{\"created\":");
            write_f64(out, created);
            out.push_bytes(b"},\"modelID\":\"\",\"providerID\":\"\",\"agent\":\"\"");
            if is_compact_summary(message) {
                out.push_bytes(b",\"isCompactSummary\":true");
            }
        }
    }
    out.push_bytes(b"}");
    Ok(())
}

/// 每条助手消息回复的消息：取它前面最近的一条用户输入或工具结果。
///
/// 只有用户输入和工具结果开始一轮回复。请求组装期写进会话的附件和扩展消息（日期、上一轮用量、
/// 技能清单等）是同一次请求的输入，不改变这一轮的归属——把它们当父消息会让客户端把回复归到
/// 附件上，那一轮就被判成没有回答。静音消息既不出现也不发消息事件，不参与归属。
fn assistant_parents<'a>(messages: &'a [Message]) -> HashMap<&'a str, &'a str> {
    let mut parents: HashMap<&str, &str> = HashMap::new();
    let mut last_user_side: Option<&str> = None;
    for message in messages {
        if message.head().is_mute {
            continue;
        }
        match message {
            Message::Assistant(_) => {
                if let Some(parent) = last_user_side {
                    parents.insert(message.head().id.0.as_str(), parent);
                }
            }
            Message::User(_) | Message::Tool(_) => {
                last_user_side = Some(message.head().id.0.as_str());
            }
            Message::Attachment(_)
            | Message::Extension(_)
            | Message::System(_)
            | Message::CompactBoundary(_)
            | Message::RevertBoundary(_) => {}
        }
    }
    parents
}

/// 消息里各文本块的内容，用换行连接。
fn text_of(message: &Message) -> String {
    message
        .blocks()
        .iter()
        .filter_map(|block| match block {
            MessageBlock::Text { text } | MessageBlock::Thinking { thinking: text } => {
                Some(text.as_str())
            }
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// 结束原因。API 出错按契约记 `error`，正常结束记 `completed`。
fn finish_of(body: &ConversationMessage) -> Option<&'static str> {
    if body.is_api_error {
        return Some("error");
    }
    match body.stop_reason.as_deref() {
        None => None,
        // 取消/断流/失败/被重试取代也是"有 stopReason"，但不能投影成 completed，
        // 否则读历史时一次失败会显示成正常完成。与 messages.rs 的规则保持一致。
        Some(reason) if is_non_success_stop(reason) => Some("error"),
        Some(_) => Some("completed"),
    }
}

/// 与 Runtime 写入侧的四个非成功终态常量保持一致。
fn is_non_success_stop(reason: &str) -> bool {
    matches!(reason, "cancelled" | "truncated" | "abandoned") || reason.starts_with("error:")
}

/// 摘要消息：压缩把整段历史替换成一条带 `isCompactSummary` 标记的用户消息。
pub(super) fn is_compact_summary(message: &Message) -> bool {
    message
        .head()
        .meta
        .get("isCompactSummary")
        .and_then(Value::as_bool)
        == Some(true)
}

/// 文本片段：`view::text_part` 的流式版本（字段与值一致，不构造 `Value`）。
fn write_text_part<W: JsonSink>(out: &mut W, session_id: &str, id: &str, index: u64, text: &str) {
    out.push_bytes(b"{\"id\":");
    write_part_id(out, id, index);
    out.push_bytes(b",\"sessionID\":");
    write_json_str(out, session_id);
    out.push_bytes(b",\"messageID\":");
    write_json_str(out, id);
    out.push_bytes(b",\"type\":\"text\",\"text\":");
    write_json_str(out, text);
    out.push_byte(b'}');
}

/// 推理与工具调用片段沿用既有 `Value` 构造（不常出现，逻辑复杂且要查工具结果索引）。
fn part_json(
    session_id: &str,
    message_id: &str,
    index: usize,
    block: &MessageBlock,
    results: &HashMap<&str, (&Message, &MessageBlock)>,
    created: f64,
) -> Option<Value> {
    match block {
        MessageBlock::Thinking { thinking: text } => Some(serde_json::json!({
            "id": format!("{message_id}-{index}"),
            "sessionID": session_id,
            "messageID": message_id,
            "type": "reasoning",
            "text": text,
            "time": { "start": created },
        })),
        MessageBlock::ToolUse {
            id: call_id,
            name,
            input,
        } => {
            let id = format!("{message_id}-{index}");
            let input_map = input.as_object().cloned().unwrap_or_default();
            let start = created;
            // 工具结果为 `completed` 或 `error`；调用还没有结果时是 `pending`。
            let state = match results.get(call_id.as_str()) {
                Some((
                    result_message,
                    MessageBlock::ToolResult {
                        content, is_error, ..
                    },
                )) => {
                    let end = created_millis(&result_message.head().timestamp);
                    let text = content
                        .as_str()
                        .map_or_else(|| content.to_string(), str::to_owned);
                    if *is_error {
                        serde_json::json!({
                            "status": "error",
                            "input": input_map,
                            "error": text,
                            "time": { "start": start, "end": end },
                        })
                    } else {
                        serde_json::json!({
                            "status": "completed",
                            "input": input_map,
                            "output": text,
                            "title": name,
                            "metadata": {},
                            "time": { "start": start, "end": end },
                        })
                    }
                }
                _ => serde_json::json!({
                    "status": "pending",
                    "input": input_map,
                    "raw": input.to_string(),
                }),
            };
            Some(serde_json::json!({
                "id": id,
                "sessionID": session_id,
                "messageID": message_id,
                "type": "tool",
                "callID": call_id.as_str(),
                "tool": name,
                "state": state,
            }))
        }
        _ => None,
    }
}

/// 时间戳转毫秒（`core-wire` 用 `f64` 秒级 Unix 毫秒）。解析失败时用 0。
pub(super) fn created_millis(timestamp: &str) -> f64 {
    if let Some(millis) = fast_utc_millis(timestamp.as_bytes()) {
        return millis as f64;
    }
    chrono::DateTime::parse_from_rfc3339(timestamp)
        .map(|time| time.timestamp_millis() as f64)
        .unwrap_or_default()
}

/// 写入端最常见的 `YYYY-MM-DDTHH:MM:SS(.fff)Z` 格式快速解析；任何不符合的形状返回 `None`
/// 交由 chrono 处理，保证与原来完全一致。
fn fast_utc_millis(bytes: &[u8]) -> Option<i64> {
    fn number(bytes: &[u8], start: usize, len: usize) -> Option<i64> {
        let mut value = 0_i64;
        for offset in 0..len {
            let byte = *bytes.get(start + offset)?;
            if !byte.is_ascii_digit() {
                return None;
            }
            value = value * 10 + i64::from(byte - b'0');
        }
        Some(value)
    }
    if bytes.len() < 20
        || bytes[4] != b'-'
        || bytes[7] != b'-'
        || bytes[10] != b'T'
        || bytes[13] != b':'
        || bytes[16] != b':'
    {
        return None;
    }
    let year = number(bytes, 0, 4)?;
    let month = number(bytes, 5, 2)?;
    let day = number(bytes, 8, 2)?;
    let hour = number(bytes, 11, 2)?;
    let minute = number(bytes, 14, 2)?;
    let second = number(bytes, 17, 2)?;
    if !(1..=12).contains(&month)
        || day < 1
        || day > days_in_month(year, month)
        || hour > 23
        || minute > 59
        || second > 59
    {
        return None;
    }
    let mut index = 19;
    let mut millis = 0_i64;
    if bytes.get(index) == Some(&b'.') {
        index += 1;
        let start = index;
        while bytes.get(index).is_some_and(u8::is_ascii_digit) {
            index += 1;
        }
        let digits = index - start;
        if digits == 0 || digits > 9 {
            return None;
        }
        for offset in 0..3 {
            millis = millis * 10
                + if offset < digits {
                    i64::from(bytes[start + offset] - b'0')
                } else {
                    0
                };
        }
    }
    if bytes.get(index) != Some(&b'Z') || index + 1 != bytes.len() {
        return None;
    }
    let days = days_from_civil(year, month, day);
    Some(((days * 24 + hour) * 60 + minute) * 60_000 + second * 1000 + millis)
}

fn is_leap_year(year: i64) -> bool {
    (year % 4 == 0 && year % 100 != 0) || year % 400 == 0
}

fn days_in_month(year: i64, month: i64) -> i64 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if is_leap_year(year) => 29,
        2 => 28,
        _ => 0,
    }
}

/// 公历日期 → 1970-01-01 起的天数（Howard Hinnant 的 civil_from_days 逆变换）。
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = if year >= 0 { year } else { year - 399 } / 400;
    let year_of_era = year - era * 400;
    let month_prime = if month > 2 { month - 3 } else { month + 9 };
    let day_of_year = (153 * month_prime + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

fn write_part_id<W: JsonSink>(out: &mut W, id: &str, index: u64) {
    out.push_byte(b'"');
    write_json_str_contents(out, id);
    out.push_byte(b'-');
    write_u64(out, index);
    out.push_byte(b'"');
}

/// 写 JSON 字符串（含引号）；转义规则与 serde_json 一致，非 ASCII UTF-8 原样保留。
pub(super) fn write_json_str<W: JsonSink>(out: &mut W, value: &str) {
    out.push_byte(b'"');
    write_json_str_contents(out, value);
    out.push_byte(b'"');
}

fn write_json_str_contents<W: JsonSink>(out: &mut W, value: &str) {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let bytes = value.as_bytes();
    // 按「连续无需转义的片段 + 转义序列」成块写入，避免逐字节 push 的容量检查开销。
    let mut start = 0_usize;
    for (index, &byte) in bytes.iter().enumerate() {
        let escape: Option<&[u8]> = match byte {
            b'"' => Some(b"\\\""),
            b'\\' => Some(b"\\\\"),
            b'\n' => Some(b"\\n"),
            b'\r' => Some(b"\\r"),
            b'\t' => Some(b"\\t"),
            0x08 => Some(b"\\b"),
            0x0C => Some(b"\\f"),
            0x00..=0x1F => {
                if start < index {
                    out.push_bytes(&bytes[start..index]);
                }
                out.push_bytes(b"\\u00");
                out.push_byte(HEX[usize::from(byte >> 4)]);
                out.push_byte(HEX[usize::from(byte & 0x0F)]);
                start = index + 1;
                continue;
            }
            _ => None,
        };
        if let Some(escape) = escape {
            if start < index {
                out.push_bytes(&bytes[start..index]);
            }
            out.push_bytes(escape);
            start = index + 1;
        }
    }
    if start < bytes.len() {
        out.push_bytes(&bytes[start..]);
    }
}

fn write_u64<W: JsonSink>(out: &mut W, mut value: u64) {
    let mut buffer = [0_u8; 20];
    let mut position = buffer.len();
    loop {
        position -= 1;
        buffer[position] = b'0' + (value % 10) as u8;
        value /= 10;
        if value == 0 {
            break;
        }
    }
    out.push_bytes(&buffer[position..]);
}

fn write_f64<W: JsonSink>(out: &mut W, value: f64) {
    // JSON 数字与 serde_json 的单值序列化保持一致（整数毫秒会写成 `xxx.0`）。
    let _ = serde_json::to_writer(&mut *out, &value);
}
