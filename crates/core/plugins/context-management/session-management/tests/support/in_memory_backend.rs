//! 内存转录后端：以读取形态保存条目，模拟 JSONL 后端的链补全、可达性裁剪与读取参数。
//!
//! 只服务于测试：数据不落盘，全部工作在返回 future 之前同步完成，调用方可以直接
//! `block_on` 取值，不需要异步执行器。
//!
//! 并发窗口开关：[`InMemoryBackend::yield_reads`] 打开后，`read_events` 在返回前让出一次执行权
//! （`tokio::task::yield_now`），让并发的读取同时停在转录层内、一起到达调用方的下一步；缺省关闭。
//!
//! flush 闸门：[`InMemoryBackend::hold_flush`] 设定后，下一次 `flush` 在返回前等待被放行
//! （`Notify::notify_one`），让 dispose 链停在"已标记 disposed、尚未从注册表移除"的窗口里；
//! 只对下一次 `flush` 生效。
//!
//! append 闸门：[`InMemoryBackend::hold_append`] 设定后，下一次 `append_entry` 在条目落盘之后、
//! 返回之前等待被放行（`Notify::notify_one`），让一次消息写入停在"已越过重新查表、仍在持久化"
//! 的窗口里（调用方此时持有会话写锁）；只对下一次 `append_entry` 生效。
//!
//! 按设计忽略的入参：`expected_revision` 与 `operation_id`（会话层恒传 `None`）、
//! `key_values` 以及除 `keep_dead_branches` 外的全部 `opts` 开关；子代理转录与
//! 会话主转录共用同一份条目。

use std::collections::{HashMap, HashSet};
use std::future::ready;
use std::path::Path;
use std::sync::{Arc, Mutex};

use codeagent_plugin_session_management::codeagent::session::codec::{Projected, project};
use context_management_contracts::BoxFuture;
use context_management_contracts::session_management::session::transcript::transcript::{
    AppendReceipt, DeleteReport, EntryRecord, EntryType, EntryValue, OperationId, ReadDirection,
    ReadParams, Revision, TranscriptError, TranscriptStoreBackend, TranscriptSummary,
    TranscriptTarget,
};
use core_contracts::SessionId;
use tokio::sync::Notify;
use uuid::Uuid;

/// 磁盘 `type` / `subtype` 判别的回退边界。
const REVERT_BOUNDARY_SUBTYPE: &str = "revert_boundary";

/// 磁盘 `type="system"` / `subtype="metadata_changed"` 判别的元数据事件。
const METADATA_SUBTYPE: &str = "metadata_changed";

/// 内存转录后端；克隆共享同一份状态。
#[derive(Clone, Default)]
pub struct InMemoryBackend {
    state: Arc<Mutex<State>>,
}

#[derive(Default)]
struct State {
    /// 已登记的会话：会话 ID → 转录。
    sessions: HashMap<SessionId, SessionTranscript>,
    /// 每次成功的 `create_transcripts` 的会话，按调用顺序。
    created: Vec<SessionId>,
    /// 每次成功的 `flush` 的会话，按调用顺序。
    flushed: Vec<SessionId>,
    /// 每次 `flush` 调用的会话（含因会话未登记而失败的调用），按调用顺序。
    flush_requests: Vec<SessionId>,
    /// 为真时 `create_transcripts` 返回 `IoError`。
    fail_create: bool,
    /// 为真时 `append_entry` 返回 `IoError`，不写入条目。
    fail_append: bool,
    /// 设定后从第 n 次 `append_entry` 起（1 起算）都失败且不写入条目，直到重新设定。
    fail_append_after: Option<usize>,
    /// 为真时 `read_events` 返回 `IoError`。
    fail_reads: bool,
    /// 为真时 `list_transcripts` 返回 `IoError`。
    fail_list: bool,
    /// 为真时 `read_events` 在返回前让出一次执行权。
    yield_reads: bool,
    /// 设定后下一次 `flush` 等待它被放行才返回。
    flush_gate: Option<Arc<Notify>>,
    /// 设定后下一次 `append_entry` 在条目落盘后等待它被放行才返回。
    append_gate: Option<Arc<Notify>>,
    /// 每次 `append_entry` 的调用参数（含被幂等/修订检查拦下的调用），按调用顺序。
    append_calls: Vec<AppendCall>,
    /// 每次 `read_events` 的查询参数，按调用顺序。
    read_calls: Vec<ReadCall>,
}

/// 一次 `append_entry` 调用的可断言参数。
#[derive(Clone, Debug)]
pub struct AppendCall {
    pub session_id: SessionId,
    pub operation_id: Option<OperationId>,
    pub expected_revision: Option<Revision>,
    /// 条目的磁盘 `type`（`system` 条目为 `type/subtype`）。
    pub kind: String,
}

/// 一次 `read_events` 调用的可断言参数。
#[derive(Clone, Debug)]
pub struct ReadCall {
    pub session_id: SessionId,
    pub from: Revision,
    pub to: Option<Revision>,
    pub select: Option<Vec<EntryType>>,
}

#[derive(Default)]
struct SessionTranscript {
    /// 行序即修订序，下标 `i` 的修订为 `i + 1`。
    entries: Vec<StoredEntry>,
    /// 修改时间（epoch 毫秒）：摘要的 `updated_at`，也作为 `EntryRecord::created_at` 返回；
    /// 由 [`InMemoryBackend::touch`] 设定。
    updated_at: u64,
    /// 首条条目写入那一刻的 `updated_at` 快照，即摘要的 `created_at`；`None` 表示尚未写入条目。
    created_at: Option<u64>,
}

struct StoredEntry {
    /// 读取形态：链字段在顶层。
    value: EntryValue,
    operation_id: Option<OperationId>,
}

impl SessionTranscript {
    /// 首条条目落盘时取一次 `created_at` 快照，之后的写入与 touch 都不再改动它。
    fn record_first_write(&mut self) {
        self.created_at.get_or_insert(self.updated_at);
    }
}

impl InMemoryBackend {
    pub fn new() -> Self {
        Self::default()
    }

    /// 以读取形态直接写入会话转录：覆盖已有条目，修订从 1 起连续编号，并登记会话。
    /// 空 `seed` 不写入条目，不算首次写入。
    pub fn seed(&self, session_id: &SessionId, entries: Vec<EntryValue>) {
        self.with(|state| {
            let transcript = state.sessions.entry(session_id.clone()).or_default();
            transcript.entries = entries
                .into_iter()
                .map(|value| StoredEntry {
                    value,
                    operation_id: None,
                })
                .collect();
            if !transcript.entries.is_empty() {
                transcript.record_first_write();
            }
        });
    }

    /// 设定摘要里的修改时间（epoch 毫秒）；会话未登记时登记一个空转录。
    pub fn touch(&self, session_id: &SessionId, updated_at: u64) {
        self.with(|state| {
            state
                .sessions
                .entry(session_id.clone())
                .or_default()
                .updated_at = updated_at;
        });
    }

    /// 让之后每次 `create_transcripts` 都失败，模拟存储初始化故障。
    pub fn fail_create(&self, on: bool) {
        self.with(|state| state.fail_create = on);
    }

    /// 让之后每次 `append_entry` 都失败且不写入条目，模拟写入故障；`on` 为假时恢复写入，
    /// 同时解除 [`Self::fail_append_after`]。
    pub fn fail_append(&self, on: bool) {
        self.with(|state| {
            state.fail_append = on;
            if !on {
                state.fail_append_after = None;
            }
        });
    }

    /// 让之后第 `n` 次 `append_entry` 起（1 起算）都失败且不写入条目，直到重新设定；
    /// 用来模拟一次多条目写入中途失败。
    pub fn fail_append_after(&self, n: usize) {
        self.with(|state| state.fail_append_after = Some(n));
    }

    /// 让之后每次 `list_transcripts` 都失败，模拟扫描目录不可读等 I/O 故障；`on` 为假时恢复。
    pub fn fail_list(&self, on: bool) {
        self.with(|state| state.fail_list = on);
    }

    /// 让之后每次 `read_events` 都失败，模拟读取故障；`on` 为假时恢复。
    pub fn fail_reads(&self, on: bool) {
        self.with(|state| state.fail_reads = on);
    }

    /// 设定 `read_events` 是否在返回前让出一次执行权；`on` 为假时恢复立即返回。
    pub fn yield_reads(&self, on: bool) {
        self.with(|state| state.yield_reads = on);
    }

    /// 让下一次 `flush` 在返回前等待 `release.notify_one()`；之后的 `flush` 立即返回。
    pub fn hold_flush(&self, release: Arc<Notify>) {
        self.with(|state| state.flush_gate = Some(release));
    }

    /// 让下一次 `append_entry` 在条目落盘之后、返回之前等待 `release.notify_one()`；之后的
    /// `append_entry` 立即返回。
    pub fn hold_append(&self, release: Arc<Notify>) {
        self.with(|state| state.append_gate = Some(release));
    }

    /// 会话的全部条目（读取形态，含死分支）；会话未登记时为空。
    pub fn entries(&self, session_id: &SessionId) -> Vec<EntryValue> {
        self.with(|state| {
            state
                .sessions
                .get(session_id)
                .map(|transcript| {
                    transcript
                        .entries
                        .iter()
                        .map(|stored| stored.value.clone())
                        .collect()
                })
                .unwrap_or_default()
        })
    }

    /// 默认读取参数下的条目（读取形态）：只含当前链上可达的条目，按修订升序；
    /// 会话未登记时为空。
    pub fn reachable(&self, session_id: &SessionId) -> Vec<EntryValue> {
        futures_executor::block_on(self.read_events(
            &TranscriptTarget::Session(session_id.clone()),
            &ReadParams::default(),
        ))
        .unwrap_or_default()
        .into_iter()
        .map(|record| record.entry)
        .collect()
    }

    /// 每次成功的 `create_transcripts` 的会话，按调用顺序。
    pub fn created(&self) -> Vec<SessionId> {
        self.with(|state| state.created.clone())
    }

    /// 每次成功的 `flush` 的会话，按调用顺序。
    pub fn flushed(&self) -> Vec<SessionId> {
        self.with(|state| state.flushed.clone())
    }

    /// 每次 `flush` 调用的会话（含因会话未登记而失败的调用），按调用顺序：用来区分"没有发起
    /// flush"与"发起了但失败"。
    pub fn flush_requests(&self) -> Vec<SessionId> {
        self.with(|state| state.flush_requests.clone())
    }

    /// 每次 `append_entry` 的调用参数，按调用顺序。
    pub fn append_calls(&self) -> Vec<AppendCall> {
        self.with(|state| state.append_calls.clone())
    }

    /// 每次 `read_events` 的查询参数，按调用顺序。
    pub fn read_calls(&self) -> Vec<ReadCall> {
        self.with(|state| state.read_calls.clone())
    }

    fn with<R>(&self, update: impl FnOnce(&mut State) -> R) -> R {
        let mut state = self.state.lock().expect("in-memory transcript poisoned");
        update(&mut state)
    }
}

impl TranscriptStoreBackend for InMemoryBackend {
    fn kind(&self) -> &'static str {
        "jsonl"
    }

    fn create_transcripts<'a>(
        &'a self,
        session_id: &'a SessionId,
        _working_directory: &'a Path,
    ) -> BoxFuture<'a, Result<(), TranscriptError>> {
        Box::pin(ready(self.with(|state| {
            if state.fail_create {
                return Err(io_error(session_id, "create_transcripts forced to fail"));
            }
            // 已有转录直接复用，不改动条目。
            state.sessions.entry(session_id.clone()).or_default();
            state.created.push(session_id.clone());
            Ok(())
        })))
    }

    fn append_entry<'a>(
        &'a self,
        session_id: &'a SessionId,
        entry: EntryValue,
        expected_revision: Option<Revision>,
        operation_id: Option<OperationId>,
    ) -> BoxFuture<'a, Result<AppendReceipt, TranscriptError>> {
        let (result, gate) = self.with(|state| {
            state.append_calls.push(AppendCall {
                session_id: session_id.clone(),
                operation_id: operation_id.clone(),
                expected_revision,
                kind: describe_entry(&entry),
            });
            (
                append(state, session_id, entry, expected_revision, operation_id),
                state.append_gate.take(),
            )
        });
        match gate {
            None => Box::pin(ready(result)),
            Some(release) => Box::pin(async move {
                release.notified().await;
                result
            }),
        }
    }

    fn read_events<'a>(
        &'a self,
        target: &'a TranscriptTarget,
        params: &'a ReadParams,
    ) -> BoxFuture<'a, Result<Vec<EntryRecord>, TranscriptError>> {
        let (result, yield_first) = self.with(|state| {
            let session_id = session_of(target);
            if state.fail_reads {
                return (
                    Err(io_error(session_id, "read_events forced to fail")),
                    state.yield_reads,
                );
            }
            state.read_calls.push(ReadCall {
                session_id: session_id.clone(),
                from: params.range.from,
                to: params.range.to,
                select: params.select.clone(),
            });
            let result = state
                .sessions
                .get(session_id)
                .ok_or_else(|| unavailable(session_id))
                .map(|transcript| select_records(transcript, params));
            (result, state.yield_reads)
        });
        if yield_first {
            // 结果已经算好；只把"返回"推迟到让出之后，并发的调用因此得以同时停在读取里。
            Box::pin(async move {
                tokio::task::yield_now().await;
                result
            })
        } else {
            Box::pin(ready(result))
        }
    }

    fn flush<'a>(
        &'a self,
        session_id: &'a SessionId,
    ) -> BoxFuture<'a, Result<(), TranscriptError>> {
        let (result, gate) = self.with(|state| {
            state.flush_requests.push(session_id.clone());
            let result = if !state.sessions.contains_key(session_id) {
                Err(unavailable(session_id))
            } else {
                state.flushed.push(session_id.clone());
                Ok(())
            };
            (result, state.flush_gate.take())
        });
        match gate {
            None => Box::pin(ready(result)),
            Some(release) => Box::pin(async move {
                release.notified().await;
                result
            }),
        }
    }

    fn delete_transcript<'a>(
        &'a self,
        session_id: &'a SessionId,
        await_deletion: bool,
    ) -> BoxFuture<'a, Result<DeleteReport, TranscriptError>> {
        Box::pin(ready(self.with(|state| {
            let removed = state.sessions.remove(session_id).is_some();
            Ok(DeleteReport {
                session_id: session_id.as_str().to_owned(),
                unflushed_count: 0,
                file_removed: await_deletion.then_some(removed),
                awaited: await_deletion,
            })
        })))
    }

    fn list_transcripts(
        &self,
        limit: Option<u32>,
    ) -> BoxFuture<'_, Result<Vec<TranscriptSummary>, TranscriptError>> {
        Box::pin(ready(self.with(|state| {
            if state.fail_list {
                return Err(io_error(
                    &SessionId::new(""),
                    "list_transcripts forced to fail",
                ));
            }
            Ok(summaries(state, limit))
        })))
    }
}

/// 把契约层交来的条目补齐链字段后追加到链尾。
///
/// HEAD 写入形态的 `chain` 子对象被抬平到顶层；`uuid` 缺失时生成 v4；`parent_uuid` 取追加时的
/// 链尾，回退边界改为取 `anchor.Uuid`（`anchor` 为 `null` 或无法识别时无父，开启新链）；
/// `logical_parent_uuid` 同 `parent_uuid`，`None` 写为 JSON `null`。
fn append(
    state: &mut State,
    session_id: &SessionId,
    mut entry: EntryValue,
    expected_revision: Option<Revision>,
    operation_id: Option<OperationId>,
) -> Result<AppendReceipt, TranscriptError> {
    if state.fail_append {
        return Err(io_error(session_id, "append_entry forced to fail"));
    }
    if let Some(remaining) = state.fail_append_after {
        if remaining <= 1 {
            return Err(io_error(session_id, "append_entry forced to fail"));
        }
        state.fail_append_after = Some(remaining - 1);
    }
    let transcript = state
        .sessions
        .get(session_id)
        .ok_or_else(|| unavailable(session_id))?;
    // 幂等键：同一会话内重复提交返回原回执，不再写入。
    if let Some(operation_id) = operation_id.as_deref()
        && let Some(index) = transcript
            .entries
            .iter()
            .position(|stored| stored.operation_id.as_deref() == Some(operation_id))
    {
        let revision = index as Revision + 1;
        return Ok(AppendReceipt {
            entry_seq: revision,
            revision,
            receipt_id: format!("{session_id}:{revision}"),
            uuid: transcript.entries[index].value["uuid"]
                .as_str()
                .unwrap_or_default()
                .to_owned(),
        });
    }
    let current = transcript.entries.len() as Revision;
    if let Some(expected) = expected_revision
        && expected != current
    {
        return Err(TranscriptError::StaleRevision {
            expected,
            actual: current,
        });
    }
    let transcript = state
        .sessions
        .get_mut(session_id)
        .ok_or_else(|| unavailable(session_id))?;
    let chain_tail = transcript
        .entries
        .last()
        .and_then(|stored| stored.value["uuid"].as_str())
        .map(str::to_owned);
    let parent = if is_revert_boundary(&entry) {
        entry["anchor"]["Uuid"]
            .as_str()
            .filter(|uuid| !uuid.is_empty())
            .map(str::to_owned)
    } else {
        chain_tail
    };
    let uuid = lift_chain(&mut entry).unwrap_or_else(|| Uuid::new_v4().to_string());
    if let Some(object) = entry.as_object_mut() {
        let parent = parent.map(EntryValue::String).unwrap_or(EntryValue::Null);
        object.insert("uuid".to_owned(), EntryValue::String(uuid.clone()));
        object.insert(
            "session_id".to_owned(),
            EntryValue::String(session_id.as_str().to_owned()),
        );
        object.insert("parent_uuid".to_owned(), parent.clone());
        object.insert("logical_parent_uuid".to_owned(), parent);
    }

    transcript.record_first_write();
    transcript.entries.push(StoredEntry {
        value: entry,
        operation_id,
    });
    let revision = transcript.entries.len() as Revision;
    Ok(AppendReceipt {
        entry_seq: revision,
        revision,
        receipt_id: format!("{session_id}:{revision}"),
        uuid,
    })
}

/// 把 `chain` 子对象的字段抬到顶层（顶层已有的键优先），返回条目最终采用的 `uuid`。
fn lift_chain(entry: &mut EntryValue) -> Option<String> {
    let object = entry.as_object_mut()?;
    if let Some(chain) = object.remove("chain").and_then(|chain| match chain {
        EntryValue::Object(chain) => Some(chain),
        _ => None,
    }) {
        for (key, value) in chain {
            if !object.contains_key(&key) {
                object.insert(key, value);
            }
        }
    }
    object
        .get("uuid")
        .and_then(EntryValue::as_str)
        .filter(|uuid| !uuid.is_empty())
        .map(str::to_owned)
}

fn is_revert_boundary(entry: &EntryValue) -> bool {
    entry["type"] == "system" && entry["subtype"] == REVERT_BOUNDARY_SUBTYPE
}

/// 条目的可断言类型描述：`type` 或 `type/subtype`。
fn describe_entry(entry: &EntryValue) -> String {
    let disk_type = entry["type"].as_str().unwrap_or_default();
    match entry["subtype"].as_str() {
        Some(subtype) => format!("{disk_type}/{subtype}"),
        None => disk_type.to_owned(),
    }
}

fn session_of(target: &TranscriptTarget) -> &SessionId {
    match target {
        TranscriptTarget::Session(session_id) => session_id,
        TranscriptTarget::Agent { session_id, .. } => session_id,
    }
}

fn unavailable(session_id: &SessionId) -> TranscriptError {
    TranscriptError::BackendUnavailable {
        session_id: session_id.as_str().to_owned(),
    }
}

fn io_error(session_id: &SessionId, reason: &str) -> TranscriptError {
    TranscriptError::IoError {
        session_id: session_id.as_str().to_owned(),
        reason: reason.to_owned(),
    }
}

/// 按读取参数筛选条目，结果恒按修订升序。
///
/// 依次应用 `range` 闭区间、`select` 类型过滤、可达性裁剪，最后按 `limit` 截取：
/// `Forward` 保留区间的前若干条，`Backward` 保留后若干条。`ReadParams::limit` 与
/// `ReadRange::limit` 同时给出时取较小者。
fn select_records(transcript: &SessionTranscript, params: &ReadParams) -> Vec<EntryRecord> {
    let total = transcript.entries.len() as Revision;
    let from = params.range.from;
    let to = params.range.to.unwrap_or(total).min(total);
    let reachable = reachable_flags(&transcript.entries);
    let mut records: Vec<EntryRecord> = transcript
        .entries
        .iter()
        .enumerate()
        .filter(|(index, _)| {
            let revision = *index as Revision + 1;
            (from..=to).contains(&revision)
        })
        .filter(|(_, stored)| {
            params.select.as_ref().is_none_or(|select| {
                select
                    .iter()
                    .any(|entry_type| matches_entry_type(&stored.value, entry_type))
            })
        })
        .filter(|(index, _)| params.opts.keep_dead_branches || reachable[*index])
        .map(|(index, stored)| EntryRecord {
            revision: index as Revision + 1,
            entry: stored.value.clone(),
            operation_id: stored.operation_id.clone(),
            // 与本文件顶部 `SessionTranscript::created_at` 的口径一致：首条条目落盘时快照一
            // 次写入时刻，之后的写入与 `touch` 都不再改动；真实后端同样记录每条条目的写入时刻。
            created_at: transcript.created_at.unwrap_or_default(),
        })
        .collect();
    let limit = match (params.limit, params.range.limit) {
        (Some(limit), Some(range_limit)) => Some(limit.min(range_limit)),
        (Some(limit), None) | (None, Some(limit)) => Some(limit),
        (None, None) => None,
    };
    if let Some(limit) = limit {
        let keep = (limit as usize).min(records.len());
        if keep < records.len() {
            if matches!(params.direction, ReadDirection::Backward) {
                records.drain(..records.len() - keep);
            } else {
                records.truncate(keep);
            }
        }
    }
    records
}

/// 默认读视图的可达集。
///
/// 从最新的非侧链叶子（没有条目以它为父）沿 `parent_uuid` 回溯到根，途经的条目可达；
/// 没有父级且无人引用的条目（例如 [`InMemoryBackend::seed`] 写入的外部条目）各自成链，
/// 同样保持可达；找不到非侧链叶子时不剔除任何条目。
fn reachable_flags(entries: &[StoredEntry]) -> Vec<bool> {
    // 父级按 uuid 查找时取首次出现的条目。
    let mut index_by_uuid: HashMap<&str, usize> = HashMap::new();
    for (index, stored) in entries.iter().enumerate() {
        if let Some(uuid) = stored.value["uuid"].as_str() {
            index_by_uuid.entry(uuid).or_insert(index);
        }
    }
    let parents: HashSet<&str> = entries
        .iter()
        .filter_map(|stored| stored.value["parent_uuid"].as_str())
        .collect();
    let is_sidechain = |stored: &StoredEntry| stored.value["is_sidechain"] == true;
    let is_parent = |stored: &StoredEntry| {
        stored.value["uuid"]
            .as_str()
            .is_some_and(|uuid| parents.contains(uuid))
    };
    let mut reachable = vec![false; entries.len()];
    let Some(mut current) = entries
        .iter()
        .rposition(|stored| !is_sidechain(stored) && !is_parent(stored))
    else {
        reachable.fill(true);
        return reachable;
    };
    loop {
        reachable[current] = true;
        match entries[current].value["parent_uuid"]
            .as_str()
            .and_then(|uuid| index_by_uuid.get(uuid))
            .copied()
        {
            Some(parent) if !reachable[parent] => current = parent,
            Some(_) | None => break,
        }
    }
    for (index, stored) in entries.iter().enumerate() {
        if stored.value["parent_uuid"].as_str().is_none() && !is_parent(stored) {
            reachable[index] = true;
        }
    }
    reachable
}

/// 条目是否符合 `select` 的某个类型。
///
/// 消息类型覆盖四种磁盘 `type`，但不匹配带 `subtype` 的 `system` 条目——那是边界而不是消息；
/// 边界以 `type=system` 加 `subtype` 判别；其余条目类型只看磁盘 `type`。
fn matches_entry_type(entry: &EntryValue, entry_type: &EntryType) -> bool {
    let disk_type = entry["type"].as_str().unwrap_or_default();
    let subtype = entry["subtype"].as_str();
    match entry_type {
        EntryType::TranscriptMessage => {
            matches!(disk_type, "user" | "assistant" | "system" | "attachment") && subtype.is_none()
        }
        EntryType::RevertBoundary => {
            disk_type == "system" && subtype == Some(REVERT_BOUNDARY_SUBTYPE)
        }
        EntryType::MetadataChanged => disk_type == "system" && subtype == Some(METADATA_SUBTYPE),
        EntryType::CompactBoundary => disk_type == "system" && subtype == Some("compact_boundary"),
        _ => Some(disk_type) == plain_disk_type(entry_type),
    }
}

/// 既非消息也非边界的 [`EntryType`] 写入磁盘时的 `type`，与契约层 `entry_value` 一致。
fn plain_disk_type(entry_type: &EntryType) -> Option<&'static str> {
    match entry_type {
        EntryType::Summary => Some("summary"),
        EntryType::CustomTitle => Some("custom-title"),
        EntryType::AiTitle => Some("ai-title"),
        EntryType::LastPrompt => Some("last-prompt"),
        EntryType::FirstPrompt => Some("first-prompt"),
        EntryType::TaskSummary => Some("task-summary"),
        EntryType::Tag => Some("tag"),
        EntryType::AgentName => Some("agent-name"),
        EntryType::AgentColor => Some("agent-color"),
        EntryType::AgentSetting => Some("agent-setting"),
        EntryType::PrLink => Some("pr-link"),
        EntryType::FileHistorySnapshot => Some("file-history-snapshot"),
        EntryType::AttributionSnapshot => Some("attribution-snapshot"),
        EntryType::QueueOperation => Some("queue-operation"),
        EntryType::InferenceMetrics => Some("inference-metrics"),
        EntryType::Mode => Some("mode"),
        EntryType::WorktreeState => Some("worktree-state"),
        EntryType::ContentReplacement => Some("content-replacement"),
        EntryType::ThreadGoal => Some("thread-goal"),
        EntryType::PendingGoalReplacement => Some("pending-goal-replacement"),
        EntryType::SessionMetadata => Some("session-metadata"),
        EntryType::SessionTokensAccumulated => Some("session-tokens-accumulated"),
        EntryType::LegacyProgress => Some("progress"),
        EntryType::TranscriptMessage
        | EntryType::RevertBoundary
        | EntryType::MetadataChanged
        | EntryType::CompactBoundary => None,
    }
}

/// 全部会话的摘要，按 `updated_at` 升序、相同时按会话 ID 升序，再按 `limit` 截取。
fn summaries(state: &State, limit: Option<u32>) -> Vec<TranscriptSummary> {
    let mut summaries: Vec<TranscriptSummary> = state
        .sessions
        .iter()
        .map(|(session_id, transcript)| summarize(session_id, transcript))
        .collect();
    summaries.sort_by(|a, b| {
        a.updated_at
            .cmp(&b.updated_at)
            .then_with(|| a.session_id.cmp(&b.session_id))
    });
    if let Some(limit) = limit {
        summaries.truncate(limit as usize);
    }
    summaries
}

/// 单个会话的摘要。
///
/// `file_size` 是全部条目（含死分支）的序列化字节和；`message_count` 与 `first_prompt`
/// 只看当前链上可达的条目。`updated_at` 取 [`InMemoryBackend::touch`] 设定的值；
/// `created_at` 是首条条目写入那一刻的 `updated_at` 快照（写入前没有 `touch` 则为 0），
/// 之后的写入与 `touch` 不改动它。
fn summarize(session_id: &SessionId, transcript: &SessionTranscript) -> TranscriptSummary {
    let reachable = reachable_flags(&transcript.entries);
    let file_size = transcript
        .entries
        .iter()
        .map(|stored| {
            serde_json::to_vec(&stored.value)
                .map(|bytes| bytes.len() as u64)
                .unwrap_or(0)
        })
        .sum();
    let live: Vec<&EntryValue> = transcript
        .entries
        .iter()
        .zip(&reachable)
        .filter(|(_, reachable)| **reachable)
        .map(|(stored, _)| &stored.value)
        .collect();
    let message_count = live
        .iter()
        .filter(|entry| {
            matches!(project(entry), Projected::Message(_))
                && entry
                    .get("isMeta")
                    .or_else(|| entry.get("is_meta"))
                    .and_then(|value| value.as_bool())
                    != Some(true)
        })
        .count() as u64;
    let first_prompt = live
        .iter()
        .filter(|entry| entry["type"] == "user")
        .find_map(|entry| {
            entry["message"]["content"].as_array().and_then(|blocks| {
                blocks
                    .iter()
                    .find(|block| block["type"] == "text")
                    .and_then(|block| block["text"].as_str())
            })
        })
        .map(str::to_owned);
    TranscriptSummary {
        session_id: session_id.clone(),
        file_size,
        message_count,
        first_prompt,
        created_at: transcript.created_at.unwrap_or_default(),
        updated_at: transcript.updated_at,
    }
}
