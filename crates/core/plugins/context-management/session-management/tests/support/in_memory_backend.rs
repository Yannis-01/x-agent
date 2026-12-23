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

use std::collections::HashMap;
use std::future::ready;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use codeagent_plugin_session_management::codeagent::session::codec::{Projected, project};
use codeagent_plugin_session_management::codeagent::session::replay::{ReplayOptions, replay};
use context_management_contracts::BoxFuture;
use context_management_contracts::transcript::transcript::{
    AppendReceipt, BoxEntryStream, DeleteReport, EntryRecord, EntryType, EntryValue, OperationId,
    ReadChunk, ReadDirection, ReadParams, ReadStreamParams, Revision, SubSessionSummary,
    TranscriptError, TranscriptStoreBackend, TranscriptSummary, TranscriptTarget,
};
use context_management_contracts::transcript::{chunked_entries_stream, error_entry_stream};
use core_contracts::SessionId;
use tokio::sync::Notify;
use uuid::Uuid;

/// 磁盘 `type` / `subtype` 判别的回退边界。
const REVERT_BOUNDARY_SUBTYPE: &str = "revert_boundary";

/// 磁盘 `type="attachment"` / `subtype="metadata-change/{name}"` 判别的元数据事件前缀。
const METADATA_CHANGE_PREFIX: &str = "metadata-change/";

/// 磁盘 `type="system"` / `subtype="init"` 判别的会话初始化条目。
const INIT_SUBTYPE: &str = "init";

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
    /// 每次 `relocate_transcript` 的会话与目标工作目录，按调用顺序。
    relocations: Vec<(SessionId, PathBuf)>,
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
    /// 子代理会话 → 父会话：登记在这里的会话模拟「转录落在父会话目录 `subagents/` 下」。
    sub_parents: HashMap<SessionId, SessionId>,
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

    /// 把会话登记为 `parent_session_id` 的子代理会话（模拟转录落在父会话目录 `subagents/` 下）。
    pub fn set_parent(&self, session_id: &SessionId, parent_session_id: &SessionId) {
        self.with(|state| {
            state
                .sub_parents
                .insert(session_id.clone(), parent_session_id.clone());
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

    /// 每次 `relocate_transcript` 的会话与目标工作目录，按调用顺序。
    pub fn relocations(&self) -> Vec<(SessionId, PathBuf)> {
        self.with(|state| state.relocations.clone())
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
        _parent_session_id: Option<SessionId>,
    ) -> BoxFuture<'a, Result<(), TranscriptError>> {
        Box::pin(ready(self.with(|state| {
            if state.fail_create {
                return Err(io_error(session_id, "create_transcripts forced to fail"));
            }
            // 已有转录直接复用，不改动条目。新建转录带创建时刻的修改时间：真实存储按文件
            // 修改时间给出，创建期的清理扫描因此不会把刚建的会话当成过期。
            state
                .sessions
                .entry(session_id.clone())
                .or_insert_with(|| SessionTranscript {
                    updated_at: current_millis(),
                    ..SessionTranscript::default()
                });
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
            // 子代理目标：父会话必须与该会话登记的父会话一致，否则按「不属于该父会话」报不可用。
            if let TranscriptTarget::SubSession {
                parent_session_id, ..
            } = target
                && state.sub_parents.get(session_id) != Some(parent_session_id)
            {
                return (Err(unavailable(session_id)), state.yield_reads);
            }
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

    /// 内存后端没有文件可读：记录本来就在内存里，按落盘顺序切块即可（不重放视图）。
    fn read_events_stream<'a>(
        self: Arc<Self>,
        target: &'a TranscriptTarget,
        params: ReadStreamParams,
        chunk: ReadChunk,
    ) -> BoxEntryStream<'a> {
        let session_id = session_of(target);
        let (records, unavailable_error) = self.with(|state| {
            if let TranscriptTarget::SubSession {
                parent_session_id, ..
            } = target
                && state.sub_parents.get(session_id) != Some(parent_session_id)
            {
                return (Vec::new(), Some(unavailable(session_id)));
            }
            let records = state
                .sessions
                .get(session_id)
                .map(records_of)
                .unwrap_or_default();
            (records, None)
        });
        match unavailable_error {
            Some(error) => error_entry_stream(error),
            None => chunked_entries_stream(records, params.direction, chunk),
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

    /// 内存后端不做真实文件迁移：只记录迁移请求，供 `session-meta-cwd` 的 `cd` 用例断言迁移序。
    fn relocate_transcript<'a>(
        &'a self,
        session_id: &'a SessionId,
        to_working_directory: &'a Path,
    ) -> BoxFuture<'a, Result<(), TranscriptError>> {
        Box::pin(ready(self.with(|state| {
            state
                .relocations
                .push((session_id.clone(), to_working_directory.to_path_buf()));
            if state.sessions.contains_key(session_id) {
                Ok(())
            } else {
                Err(unavailable(session_id))
            }
        })))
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

    fn list_sub_transcripts<'a>(
        &'a self,
        limit: Option<u32>,
        parent_session_id: Option<&'a SessionId>,
    ) -> BoxFuture<'a, Result<Vec<SubSessionSummary>, TranscriptError>> {
        Box::pin(ready(self.with(|state| {
            Ok(sub_summaries(state, limit, parent_session_id))
        })))
    }
}

/// 把契约层交来的条目补齐标识字段后追加到文件尾。
///
/// HEAD 写入形态的 `chain` 子对象被抬平到顶层；`uuid` 缺失时生成 v4；v2 起不再有父链字段，
/// 顺序由文件顺序与操作条目决定。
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
    let uuid = lift_chain(&mut entry).unwrap_or_else(|| Uuid::new_v4().to_string());
    if let Some(object) = entry.as_object_mut() {
        object.insert("uuid".to_owned(), EntryValue::String(uuid.clone()));
        object.insert(
            "session_id".to_owned(),
            EntryValue::String(session_id.as_str().to_owned()),
        );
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
        TranscriptTarget::SubSession { session_id, .. } => session_id,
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

/// 当前 epoch 毫秒：模拟真实存储为新建转录记录的文件修改时间。
fn current_millis() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| {
            u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX)
        })
}

/// 按读取参数筛选原始条目，结果按落盘顺序。
///
/// 依次应用 `range` 闭区间、`select` 类型过滤与 `skip_file_history_snapshots`，最后按
/// `limit` 截取：`Forward` 保留区间的前若干条，`Backward` 保留后若干条。`ReadParams::limit`
/// 与 `ReadRange::limit` 同时给出时取较小者。视图重放由会话层负责，这里不做重放。
fn select_records(transcript: &SessionTranscript, params: &ReadParams) -> Vec<EntryRecord> {
    let total = transcript.entries.len() as Revision;
    let from = params.range.from;
    let to = params.range.to.unwrap_or(total).min(total);
    let mut records: Vec<EntryRecord> = records_of(transcript)
        .into_iter()
        // 夹具补的版本头不是条目：真实后端解析时不会把它读成记录。
        .filter(|record| record.entry["type"] != "format")
        .filter(|record| (from..=to).contains(&record.revision))
        .filter(|record| {
            !params.opts.skip_file_history_snapshots
                || !matches_entry_type(&record.entry, &EntryType::FileHistorySnapshot)
        })
        .filter(|record| {
            params.select.as_ref().is_none_or(|select| {
                select
                    .iter()
                    .any(|entry_type| matches_entry_type(&record.entry, entry_type))
            })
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

/// 内存条目 → 读侧记录。文件里没有 v2 版本头时（测试通过 `seed` 直接布置的外部条目）
/// 补一条修订 0 的版本头：读取时按非条目丢弃，不影响输出。
fn records_of(transcript: &SessionTranscript) -> Vec<EntryRecord> {
    let created_at = transcript.created_at.unwrap_or_default();
    let mut records = Vec::with_capacity(transcript.entries.len() + 1);
    let has_header = transcript
        .entries
        .first()
        .is_some_and(|stored| stored.value["type"] == "format");
    if !has_header {
        records.push(EntryRecord {
            revision: 0,
            entry: serde_json::json!({"type": "format", "version": 2_i64}),
            operation_id: None,
            created_at,
        });
    }
    records.extend(
        transcript
            .entries
            .iter()
            .enumerate()
            .map(|(index, stored)| EntryRecord {
                revision: index as Revision + 1,
                entry: stored.value.clone(),
                operation_id: stored.operation_id.clone(),
                // 与本文件顶部 `SessionTranscript::created_at` 的口径一致：首条条目落盘时快照
                // 一次写入时刻；真实后端同样记录每条条目的写入时刻。
                created_at,
            }),
    );
    records
}

/// 条目是否符合 `select` 的某个类型。
///
/// 消息类型覆盖 user、assistant、tool、attachment、extension 五种磁盘 `type`（可以带 `subtype`，
/// 例如附件的提供方类型或命令消息的来源细分），以及不带 `subtype` 的 `system` 条目；带
/// `subtype` 的 `system` 条目是 init 或边界而不是消息，以 `subtype` 判别；其余条目类型只看
/// 磁盘 `type`。
fn matches_entry_type(entry: &EntryValue, entry_type: &EntryType) -> bool {
    let disk_type = entry["type"].as_str().unwrap_or_default();
    let subtype = entry["subtype"].as_str();
    let is_metadata_change = disk_type == "attachment"
        && subtype.is_some_and(|subtype| {
            subtype
                .strip_prefix(METADATA_CHANGE_PREFIX)
                .is_some_and(|name| !name.is_empty())
        });
    match entry_type {
        EntryType::TranscriptMessage => {
            !is_metadata_change
                && (matches!(
                    disk_type,
                    "user" | "assistant" | "tool" | "attachment" | "extension"
                ) || (disk_type == "system" && subtype.is_none()))
        }
        EntryType::SessionInit => disk_type == "system" && subtype == Some(INIT_SUBTYPE),
        EntryType::RevertBoundary => {
            disk_type == "system" && subtype == Some(REVERT_BOUNDARY_SUBTYPE)
        }
        EntryType::MetadataChanged => is_metadata_change,
        EntryType::CompactBoundary => disk_type == "system" && subtype == Some("compact_boundary"),
        EntryType::Operation => disk_type == "operation",
        _ => Some(disk_type) == plain_disk_type(entry_type),
    }
}

/// 既非消息也非 init / 边界的 [`EntryType`] 写入磁盘时的 `type`，与契约层 `entry_value` 一致。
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
        | EntryType::SessionInit
        | EntryType::RevertBoundary
        | EntryType::MetadataChanged
        | EntryType::CompactBoundary
        | EntryType::Operation => None,
    }
}

/// 全部会话的摘要，按 `updated_at` 升序、相同时按会话 ID 升序，再按 `limit` 截取。
///
/// 子代理会话的转录不在主扫描范围（磁盘上它们落在父会话目录的 `subagents/` 下），因此不进这里。
fn summaries(state: &State, limit: Option<u32>) -> Vec<TranscriptSummary> {
    let mut summaries: Vec<TranscriptSummary> = state
        .sessions
        .iter()
        .filter(|(session_id, _)| !state.sub_parents.contains_key(*session_id))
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

/// 全部子代理会话的摘要（父会话 ID + 会话自己的摘要），排序与截取规则同 [`summaries`]。
fn sub_summaries(
    state: &State,
    limit: Option<u32>,
    parent_session_id: Option<&SessionId>,
) -> Vec<SubSessionSummary> {
    let mut listed: Vec<SubSessionSummary> = state
        .sub_parents
        .iter()
        .filter(|(_, parent)| parent_session_id.is_none_or(|wanted| wanted == *parent))
        .filter_map(|(session_id, parent_session_id)| {
            state
                .sessions
                .get(session_id)
                .map(|transcript| SubSessionSummary {
                    parent_session_id: parent_session_id.clone(),
                    summary: summarize(session_id, transcript),
                })
        })
        .collect();
    listed.sort_by(|left, right| {
        left.summary
            .updated_at
            .cmp(&right.summary.updated_at)
            .then_with(|| left.summary.session_id.cmp(&right.summary.session_id))
    });
    if let Some(limit) = limit {
        listed.truncate(limit as usize);
    }
    listed
}

/// 单个会话的摘要。
///
/// `file_size` 是全部条目（含死分支）的序列化字节和；`message_count` 与 `first_prompt`
/// 只看当前链上可达的条目。`updated_at` 新建时为创建时刻，之后取
/// [`InMemoryBackend::touch`] 设定的值；`created_at` 是首条条目写入那一刻的 `updated_at`
/// 快照，之后的写入与 `touch` 不改动它。
fn summarize(session_id: &SessionId, transcript: &SessionTranscript) -> TranscriptSummary {
    let file_size = transcript
        .entries
        .iter()
        .map(|stored| {
            serde_json::to_vec(&stored.value)
                .map(|bytes| bytes.len() as u64)
                .unwrap_or(0)
        })
        .sum();
    // 当前视图（v2 重放结果）；`file_size` 仍按全文件计。
    let live: Vec<EntryValue> = replay(&records_of(transcript), &ReplayOptions::default())
        .records
        .into_iter()
        .map(|record| record.entry)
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
        .find_map(|entry| match &entry["message"]["content"] {
            // 纯文本用户消息把内容写成字符串；多块消息才写成内容块数组。
            serde_json::Value::String(text) => Some(text.as_str()),
            serde_json::Value::Array(blocks) => blocks
                .iter()
                .find(|block| block["type"] == "text")
                .and_then(|block| block["text"].as_str()),
            _ => None,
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
