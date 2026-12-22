//! `/message` 分页/角色过滤的流式渲染：只物化消息元数据索引与当前窗口，不构造全量消息/JSON。

use std::collections::{HashMap, HashSet};
use std::io::{self, Write};

use agent_plugin_http::ApiError;
use axum::body::{Body, Bytes};
use axum::http::header::CONTENT_TYPE;
use axum::response::Response;
use context_management_contracts::session::{Message, MessageBlock, MessageExt};

use super::Cursor;
use super::stream::{
    ChunkWriter, JsonSink, PageQuery, created_millis, is_compact_summary, store_api_error,
    write_info, write_json_str, write_message_parts,
};
use crate::codeagent::session::message_store::{SlotId, hash_message_id};
use crate::codeagent::session::queries::MessageStreamSnapshot;
use crate::codeagent::session::view;

const TRUST_DUPLICATE_GROUP: usize = 16;
const NO_PARENT: u32 = u32::MAX;

struct DuplicateGroup {
    slots: Vec<SlotId>,
    first_slot: SlotId,
    parent_slot: Option<SlotId>,
    next_in_bucket: Option<usize>,
}

/// 一条待输出消息（同 id 的多条转录条目归并为一个 group，否则是单槽位）。
#[derive(Clone, Copy)]
struct EntryRef {
    first_slot: SlotId,
    /// 复制自 `groups` 的下标；`NO_PARENT` 表示单槽位。
    group: u32,
    /// 助手消息的父 user-side 槽位；`NO_PARENT` 表示无。
    parent_slot: u32,
}

struct PreparedPage {
    window: Vec<EntryRef>,
    groups: Vec<DuplicateGroup>,
    previous: Option<String>,
    next: Option<String>,
}

fn duplicate_hashes(snapshot: &MessageStreamSnapshot) -> HashSet<u64> {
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
    let mut duplicates = HashSet::new();
    let mut index = 0usize;
    while index < hashes.len() {
        let hash = hashes[index];
        let mut next = index + 1;
        while next < hashes.len() && hashes[next] == hash {
            next += 1;
        }
        if next - index > 1 {
            duplicates.insert(hash);
        }
        index = next;
    }
    duplicates
}

fn build_groups(
    session_id: &str,
    snapshot: &MessageStreamSnapshot,
    duplicate_hashes: &HashSet<u64>,
) -> Result<Vec<DuplicateGroup>, ApiError> {
    let mut groups: Vec<DuplicateGroup> = Vec::new();
    let mut buckets: HashMap<u64, usize> = HashMap::new();
    let mut last_user_side: Option<SlotId> = None;
    if duplicate_hashes.is_empty() {
        return Ok(groups);
    }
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
    Ok(groups)
}

fn cursor_id(cursor: &Option<Cursor>) -> Option<&str> {
    match cursor {
        Some(Cursor::Before(id) | Cursor::After(id) | Cursor::Around(id)) => Some(id),
        None => None,
    }
}

fn build_entries(
    session_id: &str,
    snapshot: &MessageStreamSnapshot,
    duplicate_hashes: &HashSet<u64>,
    groups: &[DuplicateGroup],
    page: &PageQuery,
) -> Result<(Vec<EntryRef>, Option<usize>), ApiError> {
    let cursor_text = cursor_id(&page.cursor);
    let cursor_hash = cursor_text.map(hash_message_id);
    let mut entries = Vec::new();
    let mut next_group = 0usize;
    let mut last_user_side: Option<SlotId> = None;
    let mut cursor_index = None;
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
        let group_at_slot = next_group < groups.len() && groups[next_group].first_slot == slot;
        let (group, role_user, parent_slot, last_slot, last_hash) = if group_at_slot {
            let group_index = next_group;
            next_group += 1;
            let group = &groups[group_index];
            let last_slot = *group.slots.last().expect("duplicate group has slot");
            let last_meta = snapshot.slot_meta(last_slot).unwrap_or(meta);
            (
                group_index as u32,
                !last_meta.flags.is_assistant(),
                group.parent_slot.unwrap_or(NO_PARENT),
                last_slot,
                last_meta.message_id_hash,
            )
        } else if duplicate_hashes.contains(&hash) {
            if meta.flags.is_user_side() {
                last_user_side = Some(slot);
            }
            continue;
        } else {
            let parent_slot = if meta.flags.is_assistant() {
                last_user_side.unwrap_or(NO_PARENT)
            } else {
                NO_PARENT
            };
            (
                NO_PARENT,
                !meta.flags.is_assistant(),
                parent_slot,
                slot,
                hash,
            )
        };
        if meta.flags.is_user_side() {
            last_user_side = Some(slot);
        }
        if page.role_user && !role_user {
            continue;
        }
        if cursor_index.is_none()
            && let Some(hash) = cursor_hash
            && hash == last_hash
        {
            let message = snapshot.load(last_slot).map_err(store_api_error)?;
            if cursor_text.is_some_and(|text| message.head().id.0 == text) {
                cursor_index = Some(entries.len());
            }
        }
        entries.push(EntryRef {
            first_slot: slot,
            group,
            parent_slot,
        });
    }
    Ok((entries, cursor_index))
}

fn page_window(
    entries: &[EntryRef],
    cursor_index: Option<usize>,
    page: &PageQuery,
) -> Result<(usize, usize), ApiError> {
    let len = entries.len();
    let unknown_cursor =
        || ApiError::invalid_request("session.invalid_request", "unknown message cursor");
    Ok(match &page.cursor {
        None => match page.limit {
            Some(limit) => (len.saturating_sub(limit), len),
            None => (0, len),
        },
        Some(Cursor::Before(_)) => {
            let end = cursor_index.ok_or_else(unknown_cursor)?;
            let start = page.limit.map_or(0, |limit| end.saturating_sub(limit));
            (start, end)
        }
        Some(Cursor::After(_)) => {
            let start = cursor_index.ok_or_else(unknown_cursor)? + 1;
            let end = page
                .limit
                .map_or(len, |limit| start.saturating_add(limit).min(len));
            (start, end)
        }
        Some(Cursor::Around(_)) => {
            let index = cursor_index.ok_or_else(unknown_cursor)?;
            match page.limit {
                None => (0, len),
                Some(limit) => super::centered_bounds(index, limit, len),
            }
        }
    })
}

fn entry_id(
    snapshot: &MessageStreamSnapshot,
    groups: &[DuplicateGroup],
    entry: &EntryRef,
) -> Result<String, ApiError> {
    let slot = if entry.group != NO_PARENT {
        *groups[entry.group as usize]
            .slots
            .last()
            .expect("duplicate group has slot")
    } else {
        entry.first_slot
    };
    let message = snapshot.load(slot).map_err(store_api_error)?;
    Ok(message.head().id.0.clone())
}

fn prepare_page(
    session_id: &str,
    snapshot: &MessageStreamSnapshot,
    page: &PageQuery,
) -> Result<PreparedPage, ApiError> {
    let duplicate_hashes = duplicate_hashes(snapshot);
    let groups = build_groups(session_id, snapshot, &duplicate_hashes)?;
    let (entries, cursor_index) =
        build_entries(session_id, snapshot, &duplicate_hashes, &groups, page)?;
    let (start, end) = page_window(&entries, cursor_index, page)?;
    let len = entries.len();
    let previous = if start > 0 && end > start {
        Some(entry_id(snapshot, &groups, &entries[start])?)
    } else {
        None
    };
    let next = if end < len && end > start {
        Some(entry_id(snapshot, &groups, &entries[end - 1])?)
    } else {
        None
    };
    let window = entries[start..end].to_vec();
    Ok(PreparedPage {
        window,
        groups,
        previous,
        next,
    })
}

fn write_parent_id(
    snapshot: &MessageStreamSnapshot,
    entry: &EntryRef,
) -> Result<Option<String>, ApiError> {
    if entry.parent_slot == NO_PARENT {
        return Ok(None);
    }
    let parent = snapshot.load(entry.parent_slot).map_err(store_api_error)?;
    Ok(Some(parent.head().id.0.clone()))
}

fn write_single_entry(
    writer: &mut ChunkWriter<'_>,
    session_id: &str,
    snapshot: &MessageStreamSnapshot,
    entry: &EntryRef,
    results: &HashMap<&str, (&Message, &MessageBlock)>,
) -> Result<(), ApiError> {
    let message = snapshot.load(entry.first_slot).map_err(store_api_error)?;
    let id = message.head().id.0.clone();
    let created = created_millis(&message.head().timestamp);
    let parent_id = write_parent_id(snapshot, entry)?;
    write_info(
        writer,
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
        writer,
        session_id,
        &id,
        &mut part_index,
        &mut first_part,
        &message,
        compact,
        results,
    )?;
    if let Some(error) = writer.take_error() {
        return Err(error);
    }
    writer.push_bytes(b"]}");
    Ok(())
}

fn write_group_entry(
    writer: &mut ChunkWriter<'_>,
    session_id: &str,
    snapshot: &MessageStreamSnapshot,
    group: &DuplicateGroup,
    parent_id: Option<&str>,
    results: &HashMap<&str, (&Message, &MessageBlock)>,
) -> Result<(), ApiError> {
    let first_message = snapshot.load(group.first_slot).map_err(store_api_error)?;
    let created = created_millis(&first_message.head().timestamp);
    let last_slot = *group.slots.last().expect("duplicate group has slot");
    let last_message = snapshot.load(last_slot).map_err(store_api_error)?;
    let id = last_message.head().id.0.clone();
    write_info(writer, session_id, &id, created, &last_message, parent_id)?;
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
            writer,
            session_id,
            &id,
            &mut part_index,
            &mut first_part,
            &message,
            compact,
            results,
        )?;
        if let Some(error) = writer.take_error() {
            return Err(error);
        }
    }
    writer.push_bytes(b"]}");
    Ok(())
}

fn render_page(
    session_id: &str,
    snapshot: &MessageStreamSnapshot,
    prepared: &PreparedPage,
    emit: &mut dyn FnMut(&mut Vec<u8>) -> Result<(), ApiError>,
) -> Result<(), ApiError> {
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
    let mut writer = ChunkWriter::new(256 * 1024, emit);
    writer.push_bytes(b"{\"data\":[");
    let mut first_entry = true;
    for entry in &prepared.window {
        if !first_entry {
            writer.push_byte(b',');
        }
        first_entry = false;
        if entry.group != NO_PARENT {
            let group = &prepared.groups[entry.group as usize];
            let parent_id = write_parent_id(snapshot, entry)?;
            write_group_entry(
                &mut writer,
                session_id,
                snapshot,
                group,
                parent_id.as_deref(),
                &results,
            )?;
        } else {
            write_single_entry(&mut writer, session_id, snapshot, entry, &results)?;
        }
    }
    writer.push_bytes(b"],\"cursor\":{\"previous\":");
    match &prepared.previous {
        Some(id) => write_json_str(&mut writer, id),
        None => writer.push_bytes(b"null"),
    }
    writer.push_bytes(b",\"next\":");
    match &prepared.next {
        Some(id) => write_json_str(&mut writer, id),
        None => writer.push_bytes(b"null"),
    }
    writer.push_bytes(b"}}");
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

const STREAM_CHUNK_BYTES: usize = 256 * 1024;

pub(super) async fn streaming_page_response(
    session_id: String,
    snapshot: MessageStreamSnapshot,
    page: PageQuery,
) -> Result<Response, ApiError> {
    let prepare_session = session_id.clone();
    let prepare_snapshot = snapshot.clone();
    let prepared = tokio::task::spawn_blocking(move || {
        prepare_page(&prepare_session, &prepare_snapshot, &page)
    })
    .await
    .map_err(|_| ApiError::internal("session messages prepare failed"))??;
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
        if let Err(error) = render_page(&session_id, &snapshot, &prepared, &mut emit) {
            let _ = sender.blocking_send(Err(io::Error::other(format!("{error:?}"))));
        }
    });
    let stream = futures_util::stream::unfold(receiver, |mut receiver| async move {
        receiver.recv().await.map(|item| (item, receiver))
    });
    Ok(Response::builder()
        .header(CONTENT_TYPE, "application/json")
        .body(Body::from_stream(stream))
        .unwrap_or_else(|_| Response::new(Body::empty())))
}
