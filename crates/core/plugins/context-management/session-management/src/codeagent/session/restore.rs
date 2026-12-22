//! 会话恢复：流式重放、旧版非流式回退与恢复状态统计。

use std::collections::{BTreeMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::UNIX_EPOCH;

use context_management_contracts::session::MessageExt;
use context_management_contracts::session::{Message, SessionError};
use context_management_contracts::transcript::transcript::BoxEntryStream;
use context_management_contracts::transcript::{
    EntryRecord, ReadChunk, ReadDirection, ReadStreamParams, TranscriptError, TranscriptSummary,
    TranscriptTarget,
};
use core_contracts::SessionId;
use futures_util::StreamExt;
use serde_json::Value;

use super::codec::{
    CwdMetaChange, InitInfo, Projected, cwd_meta_change, is_legacy_init, project, project_owned,
};
use super::ids::{legacy_message_id, legacy_message_id_bytes};
use super::message_store::{MessageStore, MessageStoreError, SlotId, SlotKind};
use super::replay::{OpKind, OpSpec, inline_record, legacy_boundary_op, parse_op};
use super::restore_prep::{PrepPool, PreparedRecord, RESTORE_BATCH_WINDOW, SimpleUserRestore};
use super::session::{Session, map_session_error};
use super::view_log::{Op, ViewLog};
use crate::codeagent::transcript_jsonl::format::RecordKind;

/// 一次恢复遍历累积出的状态；拆成独立结构，避免超长函数与大量局部可变变量。
struct RestoreAccum {
    init: Option<InitInfo>,
    entry_cwd: Option<PathBuf>,
    metadata_cwd: Option<PathBuf>,
    dropped_unreadable: u32,
    first_created_at: Option<u64>,
    first_timestamp: Option<u64>,
    init_timestamp: Option<u64>,
    message_count: u64,
    first_summary_timestamp: Option<u64>,
    last_summary_timestamp: Option<u64>,
    last_summary_timestamp_raw: Vec<u8>,
    saw_record: bool,
    pinned_slots: Vec<SlotId>,
    trailing_metadata_slots: Vec<SlotId>,
    empty_id_slots: Vec<SlotId>,
    content_message_index: usize,
    had_transcript_op: bool,
    empty_trailing_or_pinned: bool,
}

impl RestoreAccum {
    fn new() -> Self {
        Self {
            init: None,
            entry_cwd: None,
            metadata_cwd: None,
            dropped_unreadable: 0,
            first_created_at: None,
            first_timestamp: None,
            init_timestamp: None,
            message_count: 0,
            first_summary_timestamp: None,
            last_summary_timestamp: None,
            last_summary_timestamp_raw: Vec::new(),
            saw_record: false,
            pinned_slots: Vec::new(),
            trailing_metadata_slots: Vec::new(),
            empty_id_slots: Vec::new(),
            content_message_index: 0,
            had_transcript_op: false,
            empty_trailing_or_pinned: false,
        }
    }

    fn observe_simple_user(
        &mut self,
        session_id: &SessionId,
        store: &MessageStore,
        replay_log: &mut ViewLog,
        simple: SimpleUserRestore,
    ) -> Result<(), SessionError> {
        self.saw_record = true;
        if self.first_created_at.is_none() {
            self.first_created_at = Some(simple.created_at);
            self.first_timestamp = timestamp_ms_str(&simple.timestamp);
        }
        self.observe_summary_timestamp(simple.timestamp_millis, simple.timestamp.as_bytes());
        if self.entry_cwd.is_none()
            && let Some(cwd) = simple.cwd.as_deref().filter(|cwd| !cwd.is_empty())
        {
            self.entry_cwd = Some(PathBuf::from(cwd));
        }
        self.content_message_index = self.content_message_index.saturating_add(1);
        let empty_id = simple.id.is_empty();
        let legacy_bytes = if empty_id {
            Some(legacy_message_id_bytes(
                session_id,
                self.content_message_index,
            ))
        } else {
            None
        };
        let id_bytes: &[u8] = match &legacy_bytes {
            Some(bytes) => bytes.as_slice(),
            None => simple.id.as_bytes(),
        };
        let slot = store
            .insert_simple_user_text_bytes(id_bytes, &simple.uuid, &simple.timestamp, &simple.text)
            .map_err(store_session_error)?;
        self.message_count = self.message_count.saturating_add(1);
        if empty_id {
            self.empty_id_slots.push(slot);
        }
        replay_log.replay_append_slot(slot);
        Ok(())
    }

    fn observe_other(
        &mut self,
        session_id: &SessionId,
        store: &MessageStore,
        replay_log: &mut ViewLog,
        record: EntryRecord,
    ) -> Result<(), SessionError> {
        let entry = record.entry;
        let disk_type = entry.get("type").and_then(Value::as_str);
        if disk_type == Some("format") {
            return Ok(());
        }
        let kind = self.observe_common(&entry, record.created_at);
        let has_message_body = entry.get("message").is_some();
        if is_pinned(&entry) {
            return self.observe_pinned(store, entry, has_message_body);
        }
        match kind {
            Some(crate::codeagent::transcript_jsonl::format::RecordKind::Branch) => Ok(()),
            Some(crate::codeagent::transcript_jsonl::format::RecordKind::Message) => {
                self.observe_message(session_id, store, replay_log, entry, has_message_body)
            }
            Some(crate::codeagent::transcript_jsonl::format::RecordKind::Metadata) => {
                self.observe_metadata(store, replay_log, entry, has_message_body)
            }
            Some(crate::codeagent::transcript_jsonl::format::RecordKind::Op) => {
                self.observe_op(replay_log, entry)
            }
            None => Ok(()),
        }
    }

    fn observe_common(&mut self, entry: &Value, created_at: u64) -> Option<RecordKind> {
        self.saw_record = true;
        if self.first_created_at.is_none() {
            self.first_created_at = Some(created_at);
            self.first_timestamp = timestamp_ms(entry);
        }
        let kind = crate::codeagent::transcript_jsonl::format::record_kind(entry);
        match kind {
            Some(crate::codeagent::transcript_jsonl::format::RecordKind::Message) => {
                self.message_count = self.message_count.saturating_add(1);
            }
            Some(crate::codeagent::transcript_jsonl::format::RecordKind::Op) => {
                let extra = entry
                    .get("op")
                    .and_then(|op| op.get("with"))
                    .and_then(Value::as_array)
                    .map_or(0, |with| with.len() as u64);
                self.message_count = self.message_count.saturating_add(extra);
            }
            _ => {}
        }
        if let Some(timestamp) = entry.get("timestamp").and_then(Value::as_str)
            && timestamp.as_bytes() != self.last_summary_timestamp_raw.as_slice()
        {
            let parsed = crate::codeagent::transcript_jsonl::format::entry_timestamp_millis(entry);
            self.observe_summary_timestamp(parsed, timestamp.as_bytes());
        }
        if self.entry_cwd.is_none() {
            self.entry_cwd = entry
                .get("cwd")
                .and_then(Value::as_str)
                .filter(|cwd| !cwd.is_empty())
                .map(PathBuf::from);
        }
        match cwd_meta_change(entry) {
            CwdMetaChange::Set(directory) => self.metadata_cwd = Some(directory),
            CwdMetaChange::Cleared => self.metadata_cwd = None,
            CwdMetaChange::NotCwd => {}
        }
        if entry.get("type").and_then(Value::as_str) == Some("system")
            && self.init_timestamp.is_none()
            && looks_like_init(entry)
        {
            self.init_timestamp = timestamp_ms(entry);
        }
        kind
    }

    fn observe_summary_timestamp(&mut self, timestamp_ms: Option<u64>, raw: &[u8]) {
        if self.last_summary_timestamp_raw.as_slice() == raw {
            return;
        }
        self.last_summary_timestamp_raw.clear();
        self.last_summary_timestamp_raw.extend_from_slice(raw);
        if let Some(ts) = timestamp_ms {
            self.first_summary_timestamp.get_or_insert(ts);
            self.last_summary_timestamp = Some(ts);
        }
    }

    fn observe_pinned(
        &mut self,
        store: &MessageStore,
        entry: Value,
        has_message_body: bool,
    ) -> Result<(), SessionError> {
        match project_owned(entry) {
            Projected::Init(info) => {
                if self.init.is_none() {
                    self.init = Some(info);
                }
            }
            Projected::Message(message) => {
                let slot = next_slot(store)?;
                if message.head().id.0.is_empty() {
                    self.empty_id_slots.push(slot);
                    self.empty_trailing_or_pinned = true;
                }
                store
                    .insert(&message, SlotKind::Transcript)
                    .map_err(store_session_error)?;
                self.pinned_slots.push(slot);
            }
            Projected::Other => self.drop_unreadable(has_message_body),
        }
        Ok(())
    }

    fn observe_message(
        &mut self,
        session_id: &SessionId,
        store: &MessageStore,
        replay_log: &mut ViewLog,
        entry: Value,
        has_message_body: bool,
    ) -> Result<(), SessionError> {
        match project_owned(entry) {
            Projected::Init(info) => {
                if self.init.is_none() {
                    self.init = Some(info);
                }
            }
            Projected::Message(mut message) => {
                self.content_message_index = self.content_message_index.saturating_add(1);
                if message.head().id.0.is_empty() {
                    let slot = next_slot(store)?;
                    self.empty_id_slots.push(slot);
                    message.head_mut().id =
                        legacy_message_id(session_id, self.content_message_index);
                }
                replay_log
                    .replay_append(message)
                    .map_err(store_session_error)?;
            }
            Projected::Other => self.drop_unreadable(has_message_body),
        }
        Ok(())
    }

    fn observe_metadata(
        &mut self,
        store: &MessageStore,
        replay_log: &mut ViewLog,
        entry: Value,
        has_message_body: bool,
    ) -> Result<(), SessionError> {
        if let Some(spec) = legacy_boundary_op(&entry) {
            self.had_transcript_op = true;
            let keep = match spec.anchor.as_deref() {
                None => 0,
                Some(anchor) => match replay_log
                    .uuid_position(anchor)
                    .map_err(store_session_error)?
                {
                    Some(position) => position + 1,
                    None => return Ok(()),
                },
            };
            replay_log
                .apply(Op::Rewind { keep })
                .map_err(store_session_error)?;
            match project_owned(entry) {
                Projected::Init(info) => {
                    if self.init.is_none() {
                        self.init = Some(info);
                    }
                }
                Projected::Message(message) => {
                    replay_log
                        .replay_append(message)
                        .map_err(store_session_error)?;
                }
                Projected::Other => self.drop_unreadable(has_message_body),
            }
            return Ok(());
        }
        match project_owned(entry) {
            Projected::Init(info) => {
                if self.init.is_none() {
                    self.init = Some(info);
                }
            }
            Projected::Message(message) => {
                let slot = next_slot(store)?;
                if message.head().id.0.is_empty() {
                    self.empty_id_slots.push(slot);
                    self.empty_trailing_or_pinned = true;
                }
                store
                    .insert(&message, SlotKind::Inline)
                    .map_err(store_session_error)?;
                self.trailing_metadata_slots.push(slot);
            }
            Projected::Other => self.drop_unreadable(has_message_body),
        }
        Ok(())
    }

    fn observe_op(&mut self, replay_log: &mut ViewLog, entry: Value) -> Result<(), SessionError> {
        self.had_transcript_op = true;
        if let Some(spec) = parse_op(&entry) {
            // 与旧 replay::materialize 一致：非法内联条目（缺 uuid、非消息类型、缺 message
            // 载荷）丢弃，不影响其余合法条目。
            let messages = spec
                .with
                .iter()
                .filter_map(|value| inline_record(value, 0).ok())
                .filter_map(|record| match project_owned(record.entry) {
                    Projected::Message(message) => Some(message),
                    _ => None,
                })
                .collect();
            apply_transcript_op(replay_log, &spec, messages).map_err(store_session_error)?;
        }
        Ok(())
    }

    fn drop_unreadable(&mut self, has_message_body: bool) {
        if has_message_body {
            self.dropped_unreadable += 1;
        }
    }

    async fn into_restored(
        self,
        session: &Session,
        session_id: &SessionId,
        store: &MessageStore,
        mut replay_log: ViewLog,
    ) -> Result<Restored, SessionError> {
        let RestoreAccum {
            init,
            entry_cwd,
            metadata_cwd,
            dropped_unreadable,
            first_created_at,
            first_timestamp,
            init_timestamp,
            message_count,
            first_summary_timestamp,
            last_summary_timestamp,
            pinned_slots,
            trailing_metadata_slots,
            empty_id_slots,
            had_transcript_op,
            empty_trailing_or_pinned,
            ..
        } = self;
        let mut pinned_slots = pinned_slots;
        let mut trailing_metadata_slots = trailing_metadata_slots;
        // 老转录空 id 的消息：无 op 的常见路径已在流式投影时按最终顺序补号；只有发生
        // transcript op（可能改变最终顺序）或存在 pinned/trailing 空 id 消息时才做一次 O(n) 校正。
        if !empty_id_slots.is_empty() && (had_transcript_op || empty_trailing_or_pinned) {
            remap_empty_ids(
                session_id,
                store,
                &mut replay_log,
                &mut pinned_slots,
                &mut trailing_metadata_slots,
                empty_id_slots,
            )?;
        }
        let log = replay_log.finish_restored(pinned_slots, trailing_metadata_slots);
        let created_at_ms = init_timestamp
            .or_else(|| first_created_at.filter(|value| *value > 0))
            .or(first_timestamp)
            .unwrap_or(0);
        let summary = session
            .stream_summary(
                session_id,
                message_count,
                first_summary_timestamp,
                last_summary_timestamp,
            )
            .await;
        Ok(Restored {
            init,
            entry_cwd,
            metadata_cwd,
            log,
            dropped_unreadable,
            created_at_ms,
            summary,
        })
    }
}

fn next_slot(store: &MessageStore) -> Result<SlotId, SessionError> {
    u32::try_from(store.slot_count()).map_err(|_| SessionError::Internal("slot id overflow".into()))
}

fn remap_empty_ids(
    session_id: &SessionId,
    store: &MessageStore,
    replay_log: &mut ViewLog,
    pinned_slots: &mut [SlotId],
    trailing_metadata_slots: &mut [SlotId],
    empty_id_slots: Vec<SlotId>,
) -> Result<(), SessionError> {
    let empty_set: HashSet<SlotId> = empty_id_slots.into_iter().collect();
    let mut position: usize = 0;
    for slot in pinned_slots.iter_mut() {
        position += 1;
        if empty_set.contains(slot) {
            let mut message = store.load(*slot).map_err(store_session_error)?;
            message.head_mut().id = legacy_message_id(session_id, position);
            *slot = store
                .insert(&message, SlotKind::Transcript)
                .map_err(store_session_error)?;
        }
    }
    let view_len = replay_log.len();
    for index in 0..view_len {
        let slot = replay_log.view_slots()[index];
        position += 1;
        if empty_set.contains(&slot) {
            let mut message = store.load(slot).map_err(store_session_error)?;
            message.head_mut().id = legacy_message_id(session_id, position);
            let replacement = store
                .insert(&message, SlotKind::Transcript)
                .map_err(store_session_error)?;
            replay_log
                .replace_replay_slot_at(index, replacement)
                .map_err(store_session_error)?;
        }
    }
    for slot in trailing_metadata_slots.iter_mut() {
        position += 1;
        if empty_set.contains(slot) {
            let mut message = store.load(*slot).map_err(store_session_error)?;
            message.head_mut().id = legacy_message_id(session_id, position);
            *slot = store
                .insert(&message, SlotKind::Transcript)
                .map_err(store_session_error)?;
        }
    }
    Ok(())
}

enum PumpOutcome {
    Complete,
    BranchFallback,
}

impl Session {
    /// 冷启动流式重放：单次流式读取 batch，边重放边投影消息到分页存储并统计摘要；不保留整份记录列表。
    pub(super) async fn restore_streaming(
        &self,
        session_id: &SessionId,
        parent_session_id: Option<&SessionId>,
        swap_dir: PathBuf,
        swap_ram_budget: usize,
    ) -> Result<Restored, SessionError> {
        let target = match parent_session_id {
            Some(parent) => TranscriptTarget::SubSession {
                session_id: session_id.clone(),
                parent_session_id: parent.clone(),
            },
            None => TranscriptTarget::Session(session_id.clone()),
        };
        let params = ReadStreamParams {
            select: None,
            key_values: None,
            range: Default::default(),
            limit: None,
            direction: ReadDirection::Forward,
            skip_file_history_snapshots: false,
        };
        let mut stream =
            self.inner
                .transcript
                .api
                .read_events_stream(&target, params, ReadChunk::Batch(256));
        let store = Arc::new(MessageStore::new(swap_dir.clone(), swap_ram_budget));
        let mut replay_log = ViewLog::with_store(Arc::clone(&store));
        let mut state = RestoreAccum::new();
        let outcome = self
            .pump_restore_batches(
                session_id,
                parent_session_id,
                &mut stream,
                &store,
                &mut replay_log,
                &mut state,
            )
            .await?;
        drop(stream);
        if matches!(outcome, PumpOutcome::BranchFallback) {
            let records = self.read_history(session_id, parent_session_id).await?;
            return restore(session_id, records, swap_dir, swap_ram_budget);
        }
        if !state.saw_record {
            return Err(SessionError::NotFound);
        }
        state
            .into_restored(self, session_id, &store, replay_log)
            .await
    }

    async fn pump_restore_batches(
        &self,
        session_id: &SessionId,
        _parent_session_id: Option<&SessionId>,
        stream: &mut BoxEntryStream<'_>,
        store: &MessageStore,
        replay_log: &mut ViewLog,
        state: &mut RestoreAccum,
    ) -> Result<PumpOutcome, SessionError> {
        let prep = PrepPool::new();
        let mut prepared: VecDeque<PreparedRecord> = VecDeque::new();
        let mut results: BTreeMap<u64, Vec<PreparedRecord>> = BTreeMap::new();
        let mut submitted = 0_u64;
        let mut applied = 0_u64;
        let mut stream_done = false;
        'restore: loop {
            loop {
                while !stream_done
                    && submitted.saturating_sub(applied) < RESTORE_BATCH_WINDOW as u64
                {
                    match stream.next().await {
                        Some(Ok(batch)) => {
                            if !prep.submit(submitted, batch) {
                                return Err(SessionError::Internal(
                                    "restore prepare pool stopped".into(),
                                ));
                            }
                            submitted = submitted.saturating_add(1);
                        }
                        Some(Err(TranscriptError::BackendError { .. }))
                            if !state.saw_record && submitted == 0 =>
                        {
                            return Ok(PumpOutcome::BranchFallback);
                        }
                        Some(Err(TranscriptError::BackendUnavailable { .. })) => {
                            return Err(SessionError::NotFound);
                        }
                        Some(Err(error)) => return Err(map_session_error(error)),
                        None => stream_done = true,
                    }
                }
                if let Some(items) = results.remove(&applied) {
                    applied = applied.saturating_add(1);
                    prepared.extend(items);
                    break;
                }
                if applied == submitted && stream_done {
                    break 'restore;
                }
                let Some((sequence, items)) = prep.recv() else {
                    return Err(SessionError::Internal(
                        "restore prepare pool stopped".into(),
                    ));
                };
                results.insert(sequence, items);
            }
            while let Some(item) = prepared.pop_front() {
                match item {
                    PreparedRecord::SimpleUser(simple) => {
                        state.observe_simple_user(session_id, store, replay_log, simple)?;
                    }
                    PreparedRecord::Other(record) => {
                        state.observe_other(session_id, store, replay_log, record)?;
                    }
                }
            }
        }
        Ok(PumpOutcome::Complete)
    }

    async fn stream_summary(
        &self,
        session_id: &SessionId,
        message_count: u64,
        first_timestamp: Option<u64>,
        last_timestamp: Option<u64>,
    ) -> Option<TranscriptSummary> {
        let path = self
            .inner
            .transcript
            .api
            .get_transcript_path(session_id)
            .await
            .ok()
            .flatten()?;
        let metadata = std::fs::metadata(&path).ok();
        let file_size = metadata.as_ref().map(|meta| meta.len()).unwrap_or(0);
        let mtime = metadata
            .as_ref()
            .and_then(|meta| meta.modified().ok())
            .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
            .map(|duration| u64::try_from(duration.as_millis()).unwrap_or(u64::MAX))
            .unwrap_or(0);
        Some(TranscriptSummary {
            session_id: session_id.clone(),
            file_size,
            message_count,
            first_prompt: None,
            created_at: first_timestamp.unwrap_or(mtime),
            updated_at: last_timestamp.unwrap_or(mtime),
        })
    }
}

fn store_session_error(error: MessageStoreError) -> SessionError {
    SessionError::Internal(error.to_string())
}

fn is_pinned(entry: &Value) -> bool {
    entry.get("type").and_then(Value::as_str) == Some("system")
        && entry.get("subtype").and_then(Value::as_str) == Some("init")
}

fn apply_transcript_op(
    log: &mut ViewLog,
    spec: &OpSpec,
    messages: Vec<Message>,
) -> Result<(), MessageStoreError> {
    match spec.kind {
        OpKind::Insert => {
            let mut seen = HashSet::new();
            for message in &messages {
                let uuid = message.head().uuid.clone();
                if log.uuid_position(&uuid)?.is_some() || !seen.insert(uuid) {
                    // 与旧 replay 一致：重复 uuid 的插入操作整体忽略。
                    return Ok(());
                }
            }
            let at = match spec.anchor.as_deref() {
                None => log.len(),
                Some(anchor) => match log.uuid_position(anchor)? {
                    Some(position) => position,
                    None => return Ok(()),
                },
            };
            log.apply(Op::Insert { at, messages })?;
        }
        OpKind::Delete => {
            let Some((start, end)) = locate_uuid_range(log, spec)? else {
                return Ok(());
            };
            log.apply(Op::Delete { start, end })?;
        }
        OpKind::Replace => {
            let Some((start, end)) = locate_uuid_range(log, spec)? else {
                return Ok(());
            };
            log.apply(Op::Replace {
                start,
                end,
                with: messages,
            })?;
        }
        OpKind::Rewind => {
            let keep = match spec.anchor.as_deref() {
                None => 0,
                Some(anchor) => match log.uuid_position(anchor)? {
                    Some(position) => position,
                    None => return Ok(()),
                },
            };
            log.apply(Op::Rewind { keep })?;
        }
        OpKind::Compact => {
            if spec.to.is_none() {
                let at = log.len();
                log.apply(Op::Insert { at, messages })?;
            } else {
                let Some((start, end)) = locate_uuid_range(log, spec)? else {
                    return Ok(());
                };
                log.apply(Op::Replace {
                    start,
                    end,
                    with: messages,
                })?;
            }
        }
    }
    Ok(())
}

fn locate_uuid_range(
    log: &ViewLog,
    spec: &OpSpec,
) -> Result<Option<(usize, usize)>, MessageStoreError> {
    let Some(from) = spec.from.as_deref() else {
        return Ok(None);
    };
    let Some(to) = spec.to.as_deref() else {
        return Ok(None);
    };
    let Some(start) = log.uuid_position(from)? else {
        return Ok(None);
    };
    let Some(end) = log.uuid_position(to)? else {
        return Ok(None);
    };
    Ok((start <= end).then_some((start, end)))
}

/// 恢复出的会话状态：身份、工作目录、消息日志与创建时刻，由一次遍历同时得到。
pub(super) struct Restored {
    /// 首个 init 条目记录的会话身份。
    pub(super) init: Option<InitInfo>,
    /// 首条带非空顶层 `cwd` 的条目记录的工作目录。
    pub(super) entry_cwd: Option<PathBuf>,
    /// 转录里最后一次 cwd 元数据事实给出的当前工作目录；`cd` 之后就是新目录。
    pub(super) metadata_cwd: Option<PathBuf>,
    /// 按文件顺序恢复出的消息日志。
    pub(super) log: ViewLog,
    /// 带消息体却读不出消息、被丢弃的条目数。
    pub(super) dropped_unreadable: u32,
    /// 转录记录的会话创建时刻（见原 `restored_created_at` 的优先级）。
    pub(super) created_at_ms: u64,
    /// 恢复期顺带算出的转录摘要缓存；分支回退等无法流式统计时为 `None`。
    pub(super) summary: Option<TranscriptSummary>,
}

/// 一条记录是否会被 [`Projected::Init`] 识别（供取创建时刻用，不消耗记录）。
fn looks_like_init(entry: &Value) -> bool {
    entry.get("type").and_then(Value::as_str) == Some("system")
        && (entry.get("subtype").and_then(Value::as_str) == Some("init") || is_legacy_init(entry))
}

/// 按修订顺序消费转录条目，一次遍历得到恢复所需的全部状态：
/// 首个 `Init` 给出会话身份，`Message` 投影后按序进消息日志（空 `id` 按会话 ID 与记录位置补号），
/// `Other` 跳过；`cwd` 元数据事实按序覆盖；创建时刻按 init 时间戳 → 首条 created_at → 首条时间戳取。
fn restore(
    session_id: &SessionId,
    records: Vec<EntryRecord>,
    swap_dir: PathBuf,
    swap_ram_budget: usize,
) -> Result<Restored, SessionError> {
    let mut init: Option<InitInfo> = None;
    let mut entry_cwd: Option<PathBuf> = None;
    let mut metadata_cwd: Option<PathBuf> = None;
    let mut log = ViewLog::new(swap_dir, swap_ram_budget);
    let mut dropped_unreadable = 0_u32;
    let mut message_index = 0_usize;
    let mut first_created_at: Option<u64> = None;
    let mut first_timestamp: Option<u64> = None;
    let mut init_timestamp: Option<u64> = None;

    for record in records {
        let entry = record.entry;
        if first_created_at.is_none() {
            first_created_at = Some(record.created_at);
            first_timestamp = timestamp_ms(&entry);
        }
        if entry_cwd.is_none() {
            entry_cwd = entry
                .get("cwd")
                .and_then(Value::as_str)
                .filter(|cwd| !cwd.is_empty())
                .map(PathBuf::from);
        }
        // cwd 元数据事实按修订顺序覆盖：最后一条决定当前目录，删除则回到记录目录。
        match cwd_meta_change(&entry) {
            CwdMetaChange::Set(directory) => metadata_cwd = Some(directory),
            CwdMetaChange::Cleared => metadata_cwd = None,
            CwdMetaChange::NotCwd => {}
        }
        if entry.get("type").and_then(Value::as_str) == Some("system") {
            if init_timestamp.is_none() && looks_like_init(&entry) {
                init_timestamp = timestamp_ms(&entry);
            }
        }
        let has_message_body = entry.get("message").is_some();
        match project_owned(entry) {
            Projected::Init(info) => {
                if init.is_none() {
                    init = Some(info);
                }
            }
            Projected::Message(mut message) => {
                message_index += 1;
                if message.head().id.0.is_empty() {
                    message.head_mut().id = legacy_message_id(session_id, message_index);
                }
                log.apply(Op::Append(vec![message]))
                    .map_err(|error| SessionError::Internal(error.to_string()))?;
            }
            Projected::Other => {
                if has_message_body {
                    dropped_unreadable += 1;
                }
            }
        }
    }
    let created_at_ms = init_timestamp
        .or_else(|| first_created_at.filter(|value| *value > 0))
        .or(first_timestamp)
        .unwrap_or(0);
    Ok(Restored {
        init,
        entry_cwd,
        metadata_cwd,
        log,
        dropped_unreadable,
        created_at_ms,
        summary: None,
    })
}

/// 按记录逐条重放成消息日志：消息记录追加一条消息，init 与其他记录不产生消息、也不占修订。
///
/// 恢复与不落盘分叉共用这份重放规则：它决定「哪些条目算会话内容」。返回日志与带消息体却读不出
/// 消息的条目数（被丢弃的会话内容），由调用方决定如何汇总记录。
pub(super) fn replay_records<'a>(
    records: impl IntoIterator<Item = &'a EntryRecord>,
    session_id: &SessionId,
    swap_dir: PathBuf,
    swap_ram_budget: usize,
) -> Result<(ViewLog, u32), MessageStoreError> {
    let mut log = ViewLog::new(swap_dir, swap_ram_budget);
    let mut message_index = 0;
    let mut dropped_unreadable = 0_u32;
    for record in records {
        match project(&record.entry) {
            Projected::Message(mut message) => {
                message_index += 1;
                if message.head().id.0.is_empty() {
                    message.head_mut().id = legacy_message_id(session_id, message_index);
                }
                log.apply(Op::Append(vec![message]))?;
            }
            // init 条目不属于消息日志的修订序列：实时写入只为消息操作分配修订，恢复时若
            // 替它占号，同一数字重开前后会指向不同快照。
            Projected::Init(_) => {}
            // 其余条目不进入消息日志。其中带消息体却读不出消息的条目（例如未知角色）
            // 是被丢弃的会话内容：只计数，调用方汇总记一条。
            Projected::Other => {
                if record.entry.get("message").is_some() {
                    dropped_unreadable += 1;
                }
            }
        }
    }
    Ok((log, dropped_unreadable))
}

/// 条目顶层 `timestamp`（ISO 8601）换算成 epoch 毫秒；缺失或无法解析时 `None`。
fn timestamp_ms(entry: &Value) -> Option<u64> {
    entry
        .get("timestamp")
        .and_then(Value::as_str)
        .and_then(timestamp_ms_str)
}

fn timestamp_ms_str(text: &str) -> Option<u64> {
    chrono::DateTime::parse_from_rfc3339(text)
        .ok()
        .and_then(|time| u64::try_from(time.timestamp_millis()).ok())
        .filter(|ms| *ms > 0)
}
