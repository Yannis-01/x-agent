//! transcript-jsonl 的加载与双缓存：把一个 JSONL 文件解析成按修订序排列的
//! [`EntryRecord`] 列表，并按路径缓存解析结果。
//!
//! **加载永不失败**（显式契约）：文件不存在 → 空结果（`debug`：未知会话、尚未创建的子代理
//! 文件都是正常情形，不算故障）；其他 stat / IO 异常 → `warn` 并返回已解析的部分（或空）；
//! 半行 / 空行 / 损坏行 / 类别未知的行 → 跳过 + `tracing::debug!`（含行号）。
//! 记录优先使用行内持久化的内部修订号；旧文件没有该字段时按第 i 条可解析记录的 revision 为 i
//! （从 0 起）。[`LoadedTranscript::revision`] 取最大 revision + 1，因此写入失败留下的修订空洞
//! 不会被重读时重新编号。
//!
//! # 双缓存
//! - **结果缓存**：key 为路径，值为 `{mtime, size, loaded_at, result}`。命中 = 本次 stat 的
//!   mtime **和** size 都与缓存一致，且 `loaded_at` 在 [`CACHE_TTL`] 内。空结果（0 条）不缓存；
//!   写入新路径前若条目数已达 [`CACHE_CAPACITY`]，先全清。
//! - **inflight 去重**：同一路径的并发加载共享同一个 [`OnceCell`]，只解析一次；发起方无论
//!   正常结束还是 future 被取消，都会把登记项移除（"settle 即删"）。
//! - 加载完成后**重新 stat**：只有与加载前的 stat 一致才写入结果缓存。加载期间文件发生了
//!   变化（外部追加、写队列 flush）就不缓存，下一次 [`LoadCache::load`] 重新解析——保证缓存
//!   条目的 stat 与内容一定对应，不会把"旧内容 + 新 stat"缓存成 [`CACHE_TTL`] 内的脏读。
//!
//! # 大文件
//! 文件大于 [`STREAMING_THRESHOLD_BYTES`] 时不整读：按 [`READ_CHUNK_BYTES`] 分块
//! `File::read`，维护未完成行的 carry，每凑齐一条完整行立刻解析，峰值内存约为输出大小。
//! 两条路径共用 [`split_lines`] 与 [`parse_record`]，产出完全一致；末尾没有 `\n` 的半行在
//! 两条路径下都丢弃并记 debug。
//!
//! # 并发模型
//! `entries` / `inflight` 是 `std::sync` 锁，只在同步代码段内短暂持有，绝不跨越 `.await`。
//! [`LoadCache::load`] 必须在 tokio 运行时内调用（stat 与解析都在 `spawn_blocking` 上）。

use crate::diagnostics;
use std::collections::HashMap;
use std::collections::hash_map::Entry::{Occupied, Vacant};
use std::fmt;
use std::fs::{self, File, Metadata};
use std::io::{self, ErrorKind, Read};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use context_management_contracts::transcript::transcript::{EntryRecord, Revision};
use tokio::sync::OnceCell;
use tokio::task::spawn_blocking;

use super::format::{
    BranchHead, RecordKind, RevisionSource, branch_head, format_version, parse_record,
    parse_record_with_revision_source, record_kind, split_lines,
};

const LOG_TARGET: &str = "codeagent_transcript_jsonl";

/// 超过此大小的文件走分块流式解析（设计稿 `STREAMING_THRESHOLD = 5MB`）。
pub const STREAMING_THRESHOLD_BYTES: u64 = 5 * 1024 * 1024;

/// 流式路径每次 `File::read` 的块大小（设计稿 `TRANSCRIPT_READ_CHUNK_SIZE = 1MB`）。
pub const READ_CHUNK_BYTES: usize = 1024 * 1024;

/// 结果缓存的新鲜期（设计稿 `TRANSCRIPT_CACHE_TTL = 30s`）。
pub const CACHE_TTL: Duration = Duration::from_secs(30);

/// 结果缓存容量（设计稿 `TRANSCRIPT_CACHE_CAPACITY = 50`）；写入新路径前已满则全清。
pub const CACHE_CAPACITY: usize = 50;

/// 物理行号从 1 起（诊断日志用）。
const FIRST_LINE: usize = 1;

/// 一次加载的结果：按修订序排列的记录。
#[derive(Debug)]
pub struct LoadedTranscript {
    /// 已解析记录；每条的 `revision` 优先取行内持久化值。分支指针不占号。
    pub records: Vec<EntryRecord>,
    /// 分支基线指针：文件头部声明了父会话时给出（branch 形态 fork 的产物）。
    pub(crate) branch: Option<BranchHead>,
    /// 读取失败（区别于文件确实不存在/为空）；失败结果不得用于初始化写入修订与父链。
    pub(crate) read_failed: bool,
    /// 文件第一条条目声明的格式版本；文件为空或第一条条目没有该字段时为 `None`。
    pub(crate) format: Option<u64>,
}

impl LoadedTranscript {
    /// 当前修订 = 下一条待分配的修订号 = 已持久化修订的最大值 + 1；兼容无内部修订号的旧文件。
    pub fn revision(&self) -> Revision {
        self.records
            .iter()
            .filter(|record| record_kind(&record.entry) != Some(RecordKind::Branch))
            .map(|record| record.revision)
            .max()
            .map_or(0, |revision| revision.saturating_add(1))
    }

    /// 分支基线边界：文件头部指向父会话时给出，`None` 表示自包含转录。
    pub fn branch(&self) -> Option<&BranchHead> {
        self.branch.as_ref()
    }

    /// 一个新的空结果（每次调用都是新实例；空结果不进缓存）。
    pub fn empty() -> Arc<Self> {
        Arc::new(Self {
            records: Vec::new(),
            branch: None,
            read_failed: false,
            format: None,
        })
    }
}

/// 一次 stat 的身份：mtime（平台不支持时为 `None`）+ size。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Stat {
    mtime: Option<SystemTime>,
    size: u64,
}

impl Stat {
    fn of(metadata: &Metadata) -> Self {
        Self {
            mtime: metadata.modified().ok(),
            size: metadata.len(),
        }
    }
}

/// 结果缓存条目。
#[derive(Debug)]
struct CacheEntry {
    mtime: Option<SystemTime>,
    size: u64,
    loaded_at: Instant,
    result: Arc<LoadedTranscript>,
}

/// inflight 表的值：同一路径并发加载共享的一次性结果。
type SharedLoad = Arc<OnceCell<Arc<LoadedTranscript>>>;

/// 路径 → 加载结果的双缓存（结果缓存 + inflight 去重）；`Default` 构造空缓存。
#[derive(Default)]
pub struct LoadCache {
    entries: Mutex<HashMap<PathBuf, CacheEntry>>,
    inflight: Mutex<HashMap<PathBuf, SharedLoad>>,
}

impl fmt::Debug for LoadCache {
    /// 只打印条目数：缓存里的记录可能很大，不随调试输出倾倒。
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LoadCache")
            .field("entries", &self.len())
            .finish()
    }
}

/// inflight 登记的持有凭证：由登记 cell 的那一方持有；无论 `load` 正常结束还是 future 被
/// 取消（Drop），都把**自己登记的那个** cell 从表里移除。
struct InflightGuard<'a> {
    inflight: &'a Mutex<HashMap<PathBuf, SharedLoad>>,
    path: PathBuf,
    cell: SharedLoad,
}

impl Drop for InflightGuard<'_> {
    fn drop(&mut self) {
        let mut inflight = self.inflight.lock().unwrap();
        // 只移除自己登记的 cell：表里若已换成别的加载（指针不同）则不动。
        if inflight
            .get(&self.path)
            .is_some_and(|cell| Arc::ptr_eq(cell, &self.cell))
        {
            inflight.remove(&self.path);
        }
    }
}

impl LoadCache {
    /// 加载 `path` 的全部记录；同一路径在 [`CACHE_TTL`] 内重复调用返回同一个 `Arc`。
    ///
    /// 永不失败（见模块文档）：文件不存在按空结果处理并记 `debug`，其他 stat / IO 错误记
    /// `warn`，两者都不缓存。必须在 tokio 运行时内调用。
    pub async fn load(&self, path: &Path) -> Arc<LoadedTranscript> {
        let path = path.to_path_buf();
        // ① stat：失败 → 空结果，不缓存。
        let before = match stat(&path).await {
            Ok(stat) => stat,
            Err(error) => {
                log_stat_failure(&error);
                return LoadedTranscript::empty();
            }
        };
        // ② 结果缓存命中：TTL 内且 mtime 与 size 均未变。
        if let Some(hit) = self.lookup(&path, before) {
            return hit;
        }
        // ③ inflight 去重：首个到达者登记 cell，并负责在结束时（含被取消）移除登记。
        let (cell, registered) = {
            let mut inflight = self.inflight.lock().unwrap();
            match inflight.entry(path.clone()) {
                Occupied(entry) => (Arc::clone(entry.get()), false),
                Vacant(entry) => (Arc::clone(entry.insert(Arc::new(OnceCell::new()))), true),
            }
        };
        let guard = registered.then(|| InflightGuard {
            inflight: &self.inflight,
            path: path.clone(),
            cell: Arc::clone(&cell),
        });
        // ④ 同一路径的并发加载在这里共享一次解析。
        let result = Arc::clone(cell.get_or_init(|| self.load_uncached(&path, before)).await);
        drop(guard);
        result
    }

    /// 使 `path` 的缓存结果失效；下一次 [`Self::load`] 重新解析。
    ///
    /// 只移除已缓存的结果。**进行中的加载不会被取消**：它照常完成并返回；若完成时文件自
    /// 其加载前起没有变化，它仍会写入缓存（此时内容与 stat 一致，不是脏读），因此变更类
    /// 操作应在写盘完成之后再调用本方法。
    pub fn invalidate(&self, path: &Path) {
        self.entries.lock().unwrap().remove(path);
    }

    /// 结果缓存中的条目数（不含进行中的加载）。
    pub fn len(&self) -> usize {
        self.entries.lock().unwrap().len()
    }

    /// inflight cell 的初始化体（每个 cell 只运行一次）：解析 → 空结果不缓存 → 重新 stat，
    /// 与加载前一致才写入结果缓存。
    async fn load_uncached(&self, path: &Path, before: Stat) -> Arc<LoadedTranscript> {
        let result = match spawn_blocking({
            let path = path.to_path_buf();
            move || load_from_disk(&path)
        })
        .await
        {
            Ok(result) => result,
            Err(error) => {
                agent_telemetry::event!(
                    Warn,
                    "transcript load task failed; returning empty transcript",
                );
                tracing::warn!(
                    target: LOG_TARGET,
                    { "error.type" = diagnostics::join_error_type(&error) },
                    "transcript load task failed; returning empty transcript"
                );
                return LoadedTranscript::empty();
            }
        };
        if result.records.is_empty() {
            return result;
        }
        match stat(path).await {
            Ok(after) if after == before => self.store(path, after, Arc::clone(&result)),
            Ok(after) => {
                agent_telemetry::event!(Debug, "transcript changed during load; result not cached");
                tracing::debug!(
                    target: LOG_TARGET,
                    size = after.size,
                    "transcript changed during load; result not cached"
                )
            }
            Err(error) => {
                agent_telemetry::event!(
                    Debug,
                    "transcript stat failed after load; result not cached",
                );
                tracing::debug!(
                    target: LOG_TARGET,
                    { "error.type" = diagnostics::io_error_type(&error) },
                    "transcript stat failed after load; result not cached"
                )
            }
        }
        result
    }

    /// 结果缓存命中（TTL 内且 mtime 与 size 均未变）则返回缓存的 `Arc`。
    fn lookup(&self, path: &Path, stat: Stat) -> Option<Arc<LoadedTranscript>> {
        let entries = self.entries.lock().unwrap();
        let entry = entries.get(path)?;
        (entry.mtime == stat.mtime
            && entry.size == stat.size
            && entry.loaded_at.elapsed() < CACHE_TTL)
            .then(|| Arc::clone(&entry.result))
    }

    /// 写入结果缓存（`stat` 须与 `result` 的内容对应）；写入新路径前若已满则全清。
    fn store(&self, path: &Path, stat: Stat, result: Arc<LoadedTranscript>) {
        let mut entries = self.entries.lock().unwrap();
        if !entries.contains_key(path) && entries.len() >= CACHE_CAPACITY {
            entries.clear();
        }
        entries.insert(
            path.to_path_buf(),
            CacheEntry {
                mtime: stat.mtime,
                size: stat.size,
                loaded_at: Instant::now(),
                result,
            },
        );
    }
}

/// `spawn_blocking` 上的 `fs::metadata`；阻塞任务自身的失败（panic / 运行时关闭）也包成
/// `io::Error`，调用方按 `kind()` 区分预期的 `NotFound` 与其他故障。
async fn stat(path: &Path) -> io::Result<Stat> {
    let path = path.to_path_buf();
    spawn_blocking(move || fs::metadata(&path).map(|metadata| Stat::of(&metadata)))
        .await
        .unwrap_or_else(|error| Err(io::Error::other(format!("stat task failed: {error}"))))
}

/// 加载前 stat 失败的诊断分级：文件不存在是正常情形（未知会话、尚未创建的子代理文件），
/// 只记 `debug`；其他错误（权限、路径非法、阻塞任务失败）才是故障，记 `warn`。
fn log_stat_failure(error: &io::Error) {
    if error.kind() == ErrorKind::NotFound {
        agent_telemetry::event!(
            Debug,
            "transcript file not found; returning empty transcript"
        );
        tracing::debug!(
            target: LOG_TARGET,
            "transcript file not found; returning empty transcript"
        );
    } else {
        agent_telemetry::event!(Warn, "transcript stat failed; returning empty transcript");
        tracing::warn!(
            target: LOG_TARGET,
            { "error.type" = diagnostics::io_error_type(error) },
            "transcript stat failed; returning empty transcript"
        );
    }
}

/// 阻塞线程上的完整加载：按大小选择整读或分块流式路径；永不失败。
pub(super) fn load_from_disk(path: &Path) -> Arc<LoadedTranscript> {
    let size = match fs::metadata(path) {
        Ok(metadata) => metadata.len(),
        Err(error) if error.kind() == ErrorKind::NotFound => return LoadedTranscript::empty(),
        Err(error) => {
            agent_telemetry::event!(
                Warn,
                "transcript stat failed before read; returning empty transcript",
            );
            tracing::warn!(
                target: LOG_TARGET,
                { "error.type" = diagnostics::io_error_type(&error) },
                "transcript stat failed before read; returning empty transcript"
            );
            return Arc::new(LoadedTranscript {
                records: Vec::new(),
                branch: None,
                read_failed: true,
                format: None,
            });
        }
    };
    let (records, read_failed, revision_sources) = if size > STREAMING_THRESHOLD_BYTES {
        read_streaming_checked(path)
    } else {
        read_whole_checked(path)
    };
    let mut records = records;
    normalize_branch_pointer(&mut records, &revision_sources);
    ensure_fallback_revisions_are_unique(&mut records, &revision_sources);
    // 格式版本写在文件第一条条目上（普通会话是 init 条目，分支会话是基线指针）。
    let format = records
        .first()
        .and_then(|record| format_version(&record.entry));
    let branch = records.iter().find_map(|record| branch_head(&record.entry));
    Arc::new(LoadedTranscript {
        records,
        branch,
        read_failed,
        format,
    })
}

/// 分支基线指针不占修订号：首条内容条目整体前移一位，与无指针的文件一致。
///
/// 只有按文件位置推算的修订号（`RevisionSource::Fallback`）才扣除指针位；行内显式
/// 修订号（`revision` / 旧键）是写入端已经分配好的磁盘事实，原样保留，不能再次扣位。
fn normalize_branch_pointer(records: &mut [EntryRecord], revision_sources: &[RevisionSource]) {
    if records.first().map(|record| record_kind(&record.entry)) != Some(Some(RecordKind::Branch)) {
        return;
    }
    records[0].revision = 0;
    for (record, source) in records.iter_mut().zip(revision_sources.iter()).skip(1) {
        if *source == RevisionSource::Fallback {
            record.revision = record.revision.saturating_sub(1);
        }
    }
}

/// 混合格式历史里，缺少行内修订号的记录按位置编号时不能与任何已落盘的显式编号重号
/// （既不能与前面的重号，也不能与后面的重号）：否则按修订号截取历史会多带或少带一条。
///
/// 规则：显式编号原样保留；每条位置编号取“大于此前所有修订号、且不在显式编号集合中”
/// 的最小值。显式编号之间没有可用值时不会静默重号——继续递增直到找到空位。
fn ensure_fallback_revisions_are_unique(
    records: &mut [EntryRecord],
    revision_sources: &[RevisionSource],
) {
    let mut explicit: Vec<Revision> = records
        .iter()
        .zip(revision_sources.iter())
        .filter(|(_, source)| **source != RevisionSource::Fallback)
        .map(|(record, _)| record.revision)
        .collect();
    explicit.sort_unstable();
    explicit.dedup();
    let mut max_seen: Option<Revision> = None;
    for (record, source) in records.iter_mut().zip(revision_sources.iter()) {
        // 分支指针不占修订号，不参与“已读最大修订号”。
        if record_kind(&record.entry) == Some(RecordKind::Branch) {
            continue;
        }
        if *source == RevisionSource::Fallback {
            let mut candidate = max_seen.map_or(record.revision, |max| max.saturating_add(1));
            // 跳过所有已落盘的显式编号（包括后面记录的编号）。
            while explicit.binary_search(&candidate).is_ok() {
                candidate = candidate.saturating_add(1);
            }
            record.revision = candidate;
        }
        max_seen = Some(max_seen.map_or(record.revision, |max| max.max(record.revision)));
    }
}

#[cfg(test)]
fn read_whole(path: &Path) -> Vec<EntryRecord> {
    read_whole_checked(path).0
}

fn read_whole_checked(path: &Path) -> (Vec<EntryRecord>, bool, Vec<RevisionSource>) {
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == ErrorKind::NotFound => {
            return (Vec::new(), false, Vec::new());
        }
        Err(error) => {
            agent_telemetry::event!(Warn, "transcript read failed; returning empty transcript");
            tracing::warn!(
                target: LOG_TARGET,
                { "error.type" = diagnostics::io_error_type(&error) },
                "transcript read failed; returning empty transcript"
            );
            return (Vec::new(), true, Vec::new());
        }
    };
    let mut records = Vec::new();
    let mut revision_sources = Vec::new();
    let mut line_no = FIRST_LINE;
    let consumed = parse_complete_lines_with_sources(
        &bytes,
        &mut records,
        &mut revision_sources,
        &mut line_no,
    );
    if consumed < bytes.len() {
        log_partial_tail(line_no, bytes.len() - consumed);
    }
    (records, false, revision_sources)
}

#[cfg(test)]
fn read_streaming(path: &Path) -> Vec<EntryRecord> {
    read_streaming_checked(path).0
}

fn read_streaming_checked(path: &Path) -> (Vec<EntryRecord>, bool, Vec<RevisionSource>) {
    let mut file = match File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == ErrorKind::NotFound => {
            return (Vec::new(), false, Vec::new());
        }
        Err(error) => {
            agent_telemetry::event!(Warn, "transcript open failed; returning empty transcript");
            tracing::warn!(
                target: LOG_TARGET,
                { "error.type" = diagnostics::io_error_type(&error) },
                "transcript open failed; returning empty transcript"
            );
            return (Vec::new(), true, Vec::new());
        }
    };
    let mut records = Vec::new();
    let mut revision_sources = Vec::new();
    let mut carry: Vec<u8> = Vec::new();
    let mut chunk = vec![0u8; READ_CHUNK_BYTES];
    let mut line_no = FIRST_LINE;
    loop {
        let read = match file.read(&mut chunk) {
            Ok(0) => break,
            Ok(read) => read,
            Err(error) if error.kind() == ErrorKind::Interrupted => continue,
            Err(error) => {
                agent_telemetry::event!(
                    Warn,
                    "transcript read failed; keeping records parsed so far",
                );
                tracing::warn!(
                    target: LOG_TARGET,
                    { "error.type" = diagnostics::io_error_type(&error) },
                    "transcript read failed; keeping records parsed so far"
                );
                return (records, true, revision_sources);
            }
        };
        let data = &chunk[..read];
        if carry.is_empty() {
            // 常见情形（上一块恰好以行尾结束）：直接在块上解析，不拷贝。
            let consumed = parse_complete_lines_with_sources(
                data,
                &mut records,
                &mut revision_sources,
                &mut line_no,
            );
            carry.extend_from_slice(&data[consumed..]);
        } else {
            carry.extend_from_slice(data);
            let consumed = parse_complete_lines_with_sources(
                &carry,
                &mut records,
                &mut revision_sources,
                &mut line_no,
            );
            carry.drain(..consumed);
        }
    }
    if !carry.is_empty() {
        log_partial_tail(line_no, carry.len());
    }
    (records, false, revision_sources)
}

/// 解析 `buf` 中以 `\n` 结尾的完整行并追加到 `records`；行号从 `line_no` 起按物理行连续
/// 编号（坏行也占号）并推进。返回这些完整行占用的字节数（到最后一个 `\n`，含）；其后的
/// 字节是尚未完成的半行，留给调用方作为 carry。`buf` 没有 `\n` 时返回 0 且不解析。
fn parse_complete_lines(buf: &[u8], records: &mut Vec<EntryRecord>, line_no: &mut usize) -> usize {
    let mut revision_sources = Vec::new();
    parse_complete_lines_with_sources(buf, records, &mut revision_sources, line_no)
}

fn parse_complete_lines_with_sources(
    buf: &[u8],
    records: &mut Vec<EntryRecord>,
    revision_sources: &mut Vec<RevisionSource>,
    line_no: &mut usize,
) -> usize {
    let complete = match buf.iter().rposition(|&byte| byte == b'\n') {
        Some(newline) => newline + 1,
        None => return 0,
    };
    // 以 `\n` 结尾的切片不含半行：第二个返回值恒为 false。
    let (lines, _) = split_lines(&buf[..complete]);
    for line in lines {
        parse_line(records, revision_sources, line, *line_no);
        *line_no += 1;
    }
    complete
}

/// 解析一行并以"当前记录数"为 revision 追加；空行 / 损坏行 / 类别未知的行跳过并记 debug
/// （含行号与字节数，不含行内容）。
fn parse_line(
    records: &mut Vec<EntryRecord>,
    revision_sources: &mut Vec<RevisionSource>,
    line: &[u8],
    line_no: usize,
) {
    match parse_record_with_revision_source(line, records.len() as Revision) {
        Some((record, source)) => {
            records.push(record);
            revision_sources.push(source);
        }
        None => {
            agent_telemetry::event!(
                Debug,
                "skipped transcript line: blank, corrupt or unknown entry type",
            );
            tracing::debug!(
                target: LOG_TARGET,
                line = line_no,
                bytes = line.len(),
                "skipped transcript line: blank, corrupt or unknown entry type"
            )
        }
    }
}

/// 末尾半行（没有 `\n` 结尾的残留字节）被丢弃的诊断日志。
fn log_partial_tail(line_no: usize, bytes: usize) {
    agent_telemetry::event!(
        Debug,
        "dropped trailing partial transcript line (not newline-terminated)",
    );
    tracing::debug!(
        target: LOG_TARGET,
        line = line_no,
        bytes,
        "dropped trailing partial transcript line (not newline-terminated)"
    );
}

#[cfg(test)]
#[path = "../../../tests/unit/codeagent/transcript_jsonl/load/tests.rs"]
mod tests;
