//! transcript-jsonl 的 `list_transcripts` 摘要扫描（lite）：遍历 `projects/*/*.jsonl`，为每个
//! 会话文件产出一条 [`TranscriptSummary`]，按 `updated_at` 降序返回。
//!
//! # 每个文件做什么
//! - **尾行摘要优先**：现代写入端在每条记录上写累积 `msg_count`（消息数）。列表摘要只需从
//!   文件尾部回扫到最近一条可解析记录，取该字段作为 `message_count`，再回扫到最近一个可解析
//!   `timestamp` 作为 `updated_at`；不再顺序读完整个文件。旧文件（尾行没有该字段）、尾行损坏等
//!   情况回退到下面的全文件遍历，结果与遍历口径完全一致。
//! - **全文件遍历（回退）**：`BufReader::read_until` 逐行读取（单行可达数百 KB，不用会因非法
//!   UTF-8 出错的 `lines()`），每行 [`parse_record`]：成功的行累计记录数，其中每条记录按
//!   [`super::format::entry_message_count`] 口径累计 `message_count`——这是**精确**值；同时记下
//!   首 / 末个可解析的 `timestamp`（任何记录类型，按文件顺序，不是最小 / 最大值），分别作为
//!   `created_at` / `updated_at`；一个都没有才取文件 mtime（毫秒）。
//! - **元数据字段**：`first_prompt` 属于 session-meta 的业务元数据，转录摘要不再读取文件头
//!   计算它，统一返回 `None`；列表与详情的首条提示从 session-meta 读取（与 title / cwd /
//!   permission_mode / model 同源）。`created_at` 仍从文件开头首个可解析时间戳得出，通常只需
//!   读第一行。
//!
//! # 失败语义
//! - `projects_root` 不存在 → `Ok(vec![])`；存在但不是目录、`read_dir` 失败或某个项目目录
//!   不可读 → `Err(IoError { session_id: "", reason })`：扫描结果不允许以部分列表冒充完整列表。
//! - 单个文件：文件名主干不是 UUID 形状、不是普通文件、任何 IO 错误，或非空却无一行可解析
//!   （损坏）→ 跳过 + `debug`，不影响其他文件。空文件是尚未写入条目的会话，按 0 条消息列出。
//! - 排序：`updated_at` 降序，同值按 `session_id` 升序（再同——同一会话出现在多个项目目录——
//!   按路径），保证确定性；`limit` 在排序之后截断。
//!
//! # 并发模型
//! 整段扫描（目录遍历、文件读取、解析、排序）在一次 `spawn_blocking` 内完成：只把
//! `projects_root: PathBuf` 克隆进去，不在 `.await` 之间持有 `&Layout`。本模块没有锁。

use std::fmt;
use std::fs::{self, File, Metadata};
use std::io::{self, BufRead, BufReader, ErrorKind, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use context_management_contracts::transcript::EntryTypeExt;
use context_management_contracts::transcript::transcript::{
    EntryRecord, EntryType, Revision, SubSessionSummary, TranscriptError, TranscriptSummary,
};
use core_contracts::SessionId;
use tokio::task::spawn_blocking;

use super::format::{entry_timestamp_millis, parse_record, parse_record_with_message_count};
use super::layout::{Layout, SUBAGENTS_DIR, validate_session_id};
use super::raw_scan::{plain_string, skip_json_value, skip_ws};
use super::time::parse_iso8601_millis;
use super::write_init::WriteStamp;

pub(crate) use super::format::entry_message_count as message_count;

const LOG_TARGET: &str = "codeagent_transcript_jsonl";

/// 尾行回扫的读块大小；单行超过它时跨块拼接。
const TAIL_READ_CHUNK_BYTES: usize = 64 * 1024;

/// 子代理转录文件的文件名前缀。
const AGENT_PREFIX: &str = "agent-";

/// 列表扫描单文件结果：摘要之外携带读路径可复用的头尾事实。
#[derive(Clone)]
pub struct ScannedTranscript {
    pub path: PathBuf,
    pub summary: TranscriptSummary,
    /// 文件身份快照；文件大小/mtime 变化后缓存失效。
    pub stamp: Option<WriteStamp>,
    /// 首条可解析记录是 system init 时的 init 条目。
    pub init: Option<EntryRecord>,
    /// 现代、非 branch 文件最后一条可解析记录的修订号；未知时为 None。
    pub max_revision: Option<Revision>,
}

/// 扫描 `layout.projects_root()` 下的 `*/*.jsonl`，返回按 `updated_at` 降序的会话摘要；
/// `limit` 为返回条数上限。失败语义见模块文档。
///
/// 目录遍历与文件读取都在阻塞线程池上进行；必须在 tokio 运行时内调用。
pub async fn scan_summaries(
    layout: &Layout,
    limit: Option<u32>,
) -> Result<Vec<TranscriptSummary>, TranscriptError> {
    Ok(scan_summaries_with_details(layout, limit)
        .await?
        .into_iter()
        .map(|scanned| scanned.summary)
        .collect())
}

/// 与 [`scan_summaries`] 相同，但同时返回每个摘要对应的转录文件路径，供读路径缓存落点，
/// 避免列表逐会话读取时再对每个会话做一次全局目录扫描。
pub async fn scan_summaries_with_paths(
    layout: &Layout,
    limit: Option<u32>,
) -> Result<Vec<(PathBuf, TranscriptSummary)>, TranscriptError> {
    Ok(scan_summaries_with_details(layout, limit)
        .await?
        .into_iter()
        .map(|scanned| (scanned.path, scanned.summary))
        .collect())
}

/// 与 [`scan_summaries`] 相同，同时返回每个文件的路径、init 条目与最大修订号，
/// 供读路径复用这次头尾扫描，避免逐会话再次打开文件。
pub async fn scan_summaries_with_details(
    layout: &Layout,
    limit: Option<u32>,
) -> Result<Vec<ScannedTranscript>, TranscriptError> {
    let projects_root = layout.projects_root().to_path_buf();
    spawn_blocking(move || scan_root(&projects_root, limit))
        .await
        .unwrap_or_else(|error| {
            Err(TranscriptError::IoError {
                session_id: String::new(),
                reason: format!("scan task failed: {error}"),
            })
        })
}

/// 阻塞线程上的整段扫描：根目录检查 → 遍历项目目录 → 排序 → 按 `limit` 截断。
fn scan_root(
    projects_root: &Path,
    limit: Option<u32>,
) -> Result<Vec<ScannedTranscript>, TranscriptError> {
    // 先 stat 再 read_dir：不依赖各平台对「路径是文件」报什么错误类别。
    match fs::metadata(projects_root) {
        Ok(metadata) if metadata.is_dir() => {}
        Ok(_) => return Err(scan_error(projects_root, "not a directory")),
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(scan_error(projects_root, &error)),
    }
    let mut scanned: Vec<ScannedTranscript> = Vec::new();
    let entries = fs::read_dir(projects_root).map_err(|error| scan_error(projects_root, &error))?;
    for entry in entries {
        let path = entry
            .map_err(|error| scan_error(projects_root, &error))?
            .path();
        // 只有一级子目录是项目目录；其下的普通文件（不是目录）忽略。
        if path.is_dir() {
            scan_project_dir(&path, &mut scanned)?;
        }
    }
    scanned.sort_by(|left, right| {
        right
            .summary
            .updated_at
            .cmp(&left.summary.updated_at)
            .then_with(|| left.summary.session_id.cmp(&right.summary.session_id))
            .then_with(|| left.path.cmp(&right.path))
    });
    if let Some(limit) = limit {
        scanned.truncate(limit as usize);
    }
    Ok(scanned)
}

/// 扫描一个项目目录下的会话文件，把成功的摘要连同路径追加到 `scanned`；目录不可读 → `Err`
/// （结果将不完整）。非会话文件与扫描失败的文件跳过（已记 `debug`）。
fn scan_project_dir(
    dir: &Path,
    scanned: &mut Vec<ScannedTranscript>,
) -> Result<(), TranscriptError> {
    let entries = fs::read_dir(dir).map_err(|error| scan_error(dir, &error))?;
    for entry in entries {
        let path = entry.map_err(|error| scan_error(dir, &error))?.path();
        if !path.is_file() {
            continue;
        }
        let Some(stem) = session_stem(&path) else {
            continue;
        };
        let session_id = SessionId::from(stem);
        if validate_session_id(&session_id).is_err() {
            agent_telemetry::event!(
                Debug,
                "skipped non-session file: file name is not a session id",
            );
            tracing::debug!(
                target: LOG_TARGET,
                "skipped non-session file: file name is not a session id"
            );
            continue;
        }
        if let Some(scanned_file) = scan_file_details(&path, &session_id) {
            scanned.push(scanned_file);
        }
    }
    Ok(())
}

/// 会话文件的主干：扩展名恰为 `jsonl` 且主干是合法 UTF-8 时返回它（应当是会话 ID）。
fn session_stem(path: &Path) -> Option<&str> {
    let name = path.file_name()?.to_str()?;
    // 文件名带落盘格式版本：`{session_id}.v2.jsonl`。
    name.strip_suffix(super::layout::TRANSCRIPT_SUFFIX)
}

/// 扫描 `projects/*/{父会话}/subagents/agent-{子会话}.jsonl`，返回子代理会话的摘要。
///
/// **在子代理目录下的转录就是子会话，父会话 ID 就是那个会话目录的名字**——落点本身就是父子关系，
/// 因此这里不需要读 init 条目判身份，也不依赖任何会话层的字段。父会话 ID 与文件里的会话 ID 都按
/// 会话 ID 的形状过滤（`agent-*.meta.json` 之类的旁路文件按扩展名挡掉）。
///
/// 失败语义与 [`scan_summaries`] 一致：`projects_root` 不存在返回空列表，目录不可读返回
/// `Err(IoError)`，单个文件的问题只跳过。
pub async fn scan_sub_summaries(
    layout: &Layout,
    limit: Option<u32>,
    parent_session_id: Option<&SessionId>,
) -> Result<Vec<SubSessionSummary>, TranscriptError> {
    let projects_root = layout.projects_root().to_path_buf();
    let parent_session_id = parent_session_id.cloned();
    spawn_blocking(move || scan_sub_root(&projects_root, limit, parent_session_id.as_ref()))
        .await
        .unwrap_or_else(|error| {
            Err(TranscriptError::IoError {
                session_id: String::new(),
                reason: format!("sub session scan task failed: {error}"),
            })
        })
}

/// 阻塞线程上的子代理会话扫描：遍历项目目录 → 各会话目录的 `subagents/` → 排序 → 按 `limit` 截断。
fn scan_sub_root(
    projects_root: &Path,
    limit: Option<u32>,
    parent_session_id: Option<&SessionId>,
) -> Result<Vec<SubSessionSummary>, TranscriptError> {
    match fs::metadata(projects_root) {
        Ok(metadata) if metadata.is_dir() => {}
        Ok(_) => return Err(scan_error(projects_root, "not a directory")),
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(scan_error(projects_root, &error)),
    }
    let mut scanned: Vec<SubSessionSummary> = Vec::new();
    let entries = fs::read_dir(projects_root).map_err(|error| scan_error(projects_root, &error))?;
    for entry in entries {
        let path = entry
            .map_err(|error| scan_error(projects_root, &error))?
            .path();
        if !path.is_dir() {
            continue;
        }
        match parent_session_id {
            Some(parent) => {
                let session_dir = path.join(parent.as_str());
                if session_dir.is_dir() {
                    scan_sub_session_dir(&session_dir, parent, &mut scanned)?;
                }
            }
            None => scan_sub_project_dir(&path, &mut scanned)?,
        }
    }
    scanned.sort_by(|left, right| {
        right
            .summary
            .updated_at
            .cmp(&left.summary.updated_at)
            .then_with(|| left.summary.session_id.cmp(&right.summary.session_id))
    });
    if let Some(limit) = limit {
        scanned.truncate(limit as usize);
    }
    Ok(scanned)
}

/// 扫描一个项目目录下各会话目录的 `subagents/`，把子代理会话摘要追加到 `scanned`。
///
/// `subagents/` 不存在是常态（大多数会话没有派发过子代理），不算错误；其他 IO 错误按主扫描的口径
/// 返回 `Err`。
fn scan_sub_project_dir(
    project_dir: &Path,
    scanned: &mut Vec<SubSessionSummary>,
) -> Result<(), TranscriptError> {
    let entries = fs::read_dir(project_dir).map_err(|error| scan_error(project_dir, &error))?;
    for entry in entries {
        let session_dir = entry
            .map_err(|error| scan_error(project_dir, &error))?
            .path();
        if !session_dir.is_dir() {
            continue;
        }
        let Some(directory_name) = session_dir.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        // 父会话 ID 就是目录名；项目目录下还有非会话目录（清理残留等），按 ID 形状挡掉。
        let parent_session_id = SessionId::from(directory_name);
        if validate_session_id(&parent_session_id).is_err() {
            continue;
        }
        scan_sub_session_dir(&session_dir, &parent_session_id, scanned)?;
    }
    Ok(())
}

/// 扫描一个父会话目录的 `subagents/`，把该父会话名下的子代理会话摘要追加到 `scanned`。
fn scan_sub_session_dir(
    session_dir: &Path,
    parent_session_id: &SessionId,
    scanned: &mut Vec<SubSessionSummary>,
) -> Result<(), TranscriptError> {
    let subagents = session_dir.join(SUBAGENTS_DIR);
    let files = match fs::read_dir(&subagents) {
        Ok(files) => files,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(scan_error(&subagents, &error)),
    };
    for file in files {
        let path = file.map_err(|error| scan_error(&subagents, &error))?.path();
        if !path.is_file() {
            continue;
        }
        let Some(stem) = agent_stem(&path) else {
            continue;
        };
        let session_id = SessionId::from(stem);
        if validate_session_id(&session_id).is_err() {
            continue;
        }
        let Some(summary) = scan_file(&path, &session_id) else {
            continue;
        };
        scanned.push(SubSessionSummary {
            parent_session_id: parent_session_id.clone(),
            summary,
        });
    }
    Ok(())
}

/// 子代理转录文件的主干：`agent-{会话 ID}.jsonl` 里的会话 ID。
fn agent_stem(path: &Path) -> Option<&str> {
    session_stem(path)?.strip_prefix(AGENT_PREFIX)
}

/// 扫描单个文件并只返回摘要（保留给子代理扫描与单测）。
fn scan_file(path: &Path, session_id: &SessionId) -> Option<TranscriptSummary> {
    scan_file_details(path, session_id).map(|scanned| scanned.summary)
}

/// 扫描单个会话文件，连同读路径可复用的头尾事实一起返回；任何 IO 错误，或非空却无一行
/// 可解析（损坏）→ `None`（已记 `debug`）。
fn scan_file_details(path: &Path, session_id: &SessionId) -> Option<ScannedTranscript> {
    let mut file = File::open(path)
        .map_err(|error| log_skip(session_id, &error))
        .ok()?;
    let metadata = file
        .metadata()
        .map_err(|error| log_skip(session_id, &error))
        .ok()?;
    let size = metadata.len();
    let mtime_system = metadata.modified().ok();
    let mtime = mtime_millis(&metadata);
    let stamp = Some(WriteStamp::new(size, mtime_system));
    if size == 0 {
        return Some(ScannedTranscript {
            path: path.to_path_buf(),
            summary: empty_summary(session_id, mtime),
            stamp,
            init: None,
            max_revision: None,
        });
    }
    let tail = scan_tail(&mut file, size)
        .map_err(|error| log_skip(session_id, &error))
        .ok()?;
    match tail {
        TailOutcome::Summary {
            message_count,
            updated_at,
            max_revision,
        } => {
            let head = scan_head(&mut file)
                .map_err(|error| log_skip(session_id, &error))
                .ok()?;
            let branch = head
                .first_record
                .as_ref()
                .is_some_and(|record| is_branch_record(&record.entry));
            let has_first_record = head.first_record.is_some();
            let init = head
                .first_record
                .filter(|record| is_system_init(&record.entry));
            let created_at = head.created_at.or_else(|| {
                init.as_ref()
                    .and_then(|record| entry_timestamp_millis(&record.entry))
            });
            let max_revision = if branch || !has_first_record {
                None
            } else {
                max_revision
            };
            Some(ScannedTranscript {
                path: path.to_path_buf(),
                summary: TranscriptSummary {
                    session_id: session_id.clone(),
                    file_size: size,
                    message_count,
                    first_prompt: None,
                    created_at: created_at.unwrap_or(mtime),
                    updated_at: updated_at.unwrap_or(mtime),
                },
                stamp,
                init,
                max_revision,
            })
        }
        TailOutcome::Legacy => {
            let summary = scan_file_legacy(&mut file, session_id, size, mtime)
                .map_err(|error| log_skip(session_id, &error))
                .ok()?;
            match summary {
                Some(summary) => Some(ScannedTranscript {
                    path: path.to_path_buf(),
                    summary,
                    stamp,
                    init: None,
                    max_revision: None,
                }),
                None => {
                    log_no_parseable_record(session_id, size);
                    None
                }
            }
        }
        TailOutcome::Corrupt => {
            log_no_parseable_record(session_id, size);
            None
        }
    }
}

/// 首条可解析记录及其时间戳（保留旧口径：继续找到首个带时间戳的记录）。
struct HeadScan {
    first_record: Option<EntryRecord>,
    created_at: Option<u64>,
}

fn scan_head(file: &mut File) -> io::Result<HeadScan> {
    file.seek(SeekFrom::Start(0))?;
    let mut reader = BufReader::new(&mut *file);
    let mut line = Vec::new();
    let mut first_record: Option<EntryRecord> = None;
    loop {
        line.clear();
        if reader.read_until(b'\n', &mut line)? == 0 {
            return Ok(HeadScan {
                first_record,
                created_at: None,
            });
        }
        let Some(record) = parse_record(&line, 0) else {
            continue;
        };
        if first_record.is_none() {
            first_record = Some(record.clone());
        }
        if let Some(timestamp) = entry_timestamp_millis(&record.entry) {
            return Ok(HeadScan {
                first_record,
                created_at: Some(timestamp),
            });
        }
    }
}

fn is_branch_record(entry: &serde_json::Value) -> bool {
    entry.get("type").and_then(serde_json::Value::as_str) == Some("branch")
}

fn is_system_init(entry: &serde_json::Value) -> bool {
    entry.get("type").and_then(serde_json::Value::as_str) == Some("system")
        && entry.get("subtype").and_then(serde_json::Value::as_str) == Some("init")
}

/// 空文件是尚未写入条目的会话：0 条消息，首 / 末时间都取 mtime。
fn empty_summary(session_id: &SessionId, mtime: u64) -> TranscriptSummary {
    TranscriptSummary {
        session_id: session_id.clone(),
        file_size: 0,
        message_count: 0,
        first_prompt: None,
        created_at: mtime,
        updated_at: mtime,
    }
}

/// 旧格式回退：顺序读完整个文件，精确计数并取首 / 末个可解析时间戳。
fn scan_file_legacy(
    file: &mut File,
    session_id: &SessionId,
    size: u64,
    mtime: u64,
) -> io::Result<Option<TranscriptSummary>> {
    file.seek(SeekFrom::Start(0))?;
    let stats = count_file(BufReader::new(&mut *file))?;
    if stats.records == 0 {
        return Ok(None);
    }
    Ok(Some(TranscriptSummary {
        session_id: session_id.clone(),
        file_size: size,
        message_count: stats.messages,
        first_prompt: None,
        created_at: stats.first_timestamp.unwrap_or(mtime),
        updated_at: stats.last_timestamp.unwrap_or(mtime),
    }))
}

fn log_no_parseable_record(session_id: &SessionId, size: u64) {
    agent_telemetry::event!(Debug, "skipped transcript file: no parseable record");
    tracing::debug!(
        target: LOG_TARGET,
        session_id = session_id.as_str(),
        size,
        "skipped transcript file: no parseable record"
    );
}

/// 尾行回扫的结果。
enum TailOutcome {
    /// 最近一条可解析记录带内部累积消息数：可直接产出摘要。
    Summary {
        message_count: u64,
        updated_at: Option<u64>,
        max_revision: Option<Revision>,
    },
    /// 最近一条可解析记录没有内部累积消息数（旧文件）：需全文回退扫描。
    Legacy,
    /// 非空文件里没有任何可解析记录（损坏）。
    Corrupt,
}

/// 从文件尾部向前回扫，直到拿到累积消息数与最近的可解析时间戳。
fn scan_tail(file: &mut File, size: u64) -> io::Result<TailOutcome> {
    let mut lines = TailLines::new(file, size);
    let mut saw_record = false;
    let mut message_count: Option<u64> = None;
    let mut updated_at: Option<u64> = None;
    let mut max_revision: Option<Revision> = None;
    while let Some(line) = lines.next_line()? {
        let Some((record, summary)) = parse_record_with_message_count(&line, 0) else {
            continue;
        };
        max_revision.get_or_insert(record.revision);
        if !saw_record {
            saw_record = true;
            let Some(count) = summary else {
                return Ok(TailOutcome::Legacy);
            };
            message_count = Some(count);
        }
        if updated_at.is_none() {
            updated_at = entry_timestamp_millis(&record.entry);
        }
        if message_count.is_some() && updated_at.is_some() {
            break;
        }
    }
    Ok(match message_count {
        Some(message_count) => TailOutcome::Summary {
            message_count,
            updated_at,
            max_revision,
        },
        None => TailOutcome::Corrupt,
    })
}

/// 反向按块切行：从最新的一行向更早的行迭代，支持跨块长行与末尾无换行的完整 JSON 行。
struct TailLines<'a> {
    file: &'a mut File,
    position: u64,
    carry: Vec<u8>,
    lines: std::vec::IntoIter<Vec<u8>>,
    done: bool,
}

impl<'a> TailLines<'a> {
    fn new(file: &'a mut File, size: u64) -> Self {
        Self {
            file,
            position: size,
            carry: Vec::new(),
            lines: Vec::new().into_iter(),
            done: size == 0,
        }
    }

    fn next_line(&mut self) -> io::Result<Option<Vec<u8>>> {
        loop {
            if let Some(line) = self.lines.next() {
                return Ok(Some(line));
            }
            if self.done || self.position == 0 {
                self.done = true;
                return Ok(None);
            }
            self.read_block()?;
        }
    }

    fn read_block(&mut self) -> io::Result<()> {
        let start = self.position.saturating_sub(TAIL_READ_CHUNK_BYTES as u64);
        let len = usize::try_from(self.position - start).unwrap_or(TAIL_READ_CHUNK_BYTES);
        let mut block = vec![0_u8; len];
        self.file.seek(SeekFrom::Start(start))?;
        self.file.read_exact(&mut block)?;
        self.position = start;
        block.extend_from_slice(&self.carry);
        self.carry.clear();
        let at_start = self.position == 0;
        let segments: Vec<&[u8]> = block.split(|byte| *byte == b'\n').collect();
        let last = segments.len() - 1;
        let mut lines = Vec::new();
        if segments.len() == 1 {
            if at_start {
                if !segments[0].is_empty() {
                    lines.push(segments[0].to_vec());
                }
            } else {
                self.carry = segments[0].to_vec();
            }
        } else {
            if !segments[last].is_empty() {
                lines.push(segments[last].to_vec());
            }
            for segment in segments[1..last].iter().rev() {
                if !segment.is_empty() {
                    lines.push(segment.to_vec());
                }
            }
            if at_start {
                if !segments[0].is_empty() {
                    lines.push(segments[0].to_vec());
                }
            } else {
                self.carry = segments[0].to_vec();
            }
        }
        self.lines = lines.into_iter();
        Ok(())
    }
}

/// 全文件遍历的统计：可解析记录总数、按 [`super::format::entry_message_count`] 累计的消息数、
/// 首 / 末个可解析的 `timestamp`（按文件顺序，任何记录类型）。
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct FileStats {
    records: u64,
    messages: u64,
    first_timestamp: Option<u64>,
    last_timestamp: Option<u64>,
}

/// 顺序读完 `reader`（应位于文件开头）统计 [`FileStats`]。单行可达数百 KB：用 `read_until` 读进
/// 复用的缓冲；没有 `\n` 结尾的末行仍作为一行参与解析。
fn count_file(mut reader: impl BufRead) -> io::Result<FileStats> {
    let mut stats = FileStats::default();
    let mut line: Vec<u8> = Vec::new();
    loop {
        line.clear();
        // 读到 0 字节即 EOF。
        if reader.read_until(b'\n', &mut line)? == 0 {
            return Ok(stats);
        }
        // 现代写入端的行不需要整条反序列化：只看行首的 type 与 timestamp 即可计数。
        if let Some(fast) = fast_count_line(&line) {
            stats.records += 1;
            stats.messages += fast.messages;
            if let Some(millis) = fast.timestamp {
                stats.first_timestamp.get_or_insert(millis);
                stats.last_timestamp = Some(millis);
            }
            continue;
        }
        let Some(record) = parse_record(&line, 0) else {
            continue;
        };
        stats.records += 1;
        stats.messages += message_count(&record.entry);
        if let Some(millis) = entry_timestamp_millis(&record.entry) {
            stats.first_timestamp.get_or_insert(millis);
            stats.last_timestamp = Some(millis);
        }
    }
}

/// 行首快扫结果：一条可解析记录贡献的消息数与时间戳。
struct FastLine {
    messages: u64,
    timestamp: Option<u64>,
}

/// 现代写入端产出的行：`type` 在最前，`timestamp` 在 `uuid` 之后紧邻出现。
///
/// 只覆盖不需要 `subtype` / `op` 载荷就能判定消息数的普通条目；`system`、`branch`、操作条目、
/// 旧格式（没有行内修订号或键序不同）、未知类别与损坏行都返回 `None`，交回完整解析。
fn fast_count_line(line: &[u8]) -> Option<FastLine> {
    let mut end = line.len();
    while end > 0 && line[end - 1].is_ascii_whitespace() {
        end -= 1;
    }
    if end == 0 || line[end - 1] != b'}' {
        return None;
    }
    let line = &line[..end];
    let mut at = skip_ws(line, 0);
    if line.get(at) != Some(&b'{') {
        return None;
    }
    at = skip_ws(line, at + 1);
    let (key, next) = plain_string(line, at)?;
    if key != b"type" {
        return None;
    }
    at = skip_ws(line, next);
    if line.get(at) != Some(&b':') {
        return None;
    }
    at = skip_ws(line, at + 1);
    let (disk_type, next) = plain_string(line, at)?;
    let disk_type = std::str::from_utf8(disk_type).ok()?;
    if matches!(
        disk_type,
        "system" | "attachment" | "branch" | "operation" | "op"
    ) {
        return None;
    }
    let entry_type = EntryType::from_disk(disk_type, None)?;
    let messages = u64::from(matches!(entry_type, EntryType::TranscriptMessage));
    let mut at = skip_ws(line, next);
    loop {
        if line.get(at) != Some(&b',') {
            return None;
        }
        at = skip_ws(line, at + 1);
        let (key, next) = plain_string(line, at)?;
        at = skip_ws(line, next);
        if line.get(at) != Some(&b':') {
            return None;
        }
        at = skip_ws(line, at + 1);
        match key {
            b"timestamp" => {
                let (value, next) = plain_string(line, at)?;
                return Some(FastLine {
                    messages,
                    timestamp: std::str::from_utf8(value)
                        .ok()
                        .and_then(parse_iso8601_millis),
                });
            }
            b"message" | b"content" => return None,
            _ => {
                at = skip_json_value(line, at)?;
                at = skip_ws(line, at);
            }
        }
    }
}

/// 文件 mtime 的 epoch 毫秒；平台不支持 mtime 或早于 1970 年 → 0。
fn mtime_millis(metadata: &Metadata) -> u64 {
    metadata.modified().map(system_time_millis).unwrap_or(0)
}

fn system_time_millis(time: SystemTime) -> u64 {
    time.duration_since(UNIX_EPOCH)
        .map(|elapsed| u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}

/// 目录级扫描故障：`session_id` 置空（不隶属于具体会话），`reason` 带路径与原因。
fn scan_error(path: &Path, reason: impl fmt::Display) -> TranscriptError {
    TranscriptError::IoError {
        session_id: String::new(),
        reason: format!("scanning {}: {reason}", path.display()),
    }
}

/// 单文件 IO 错误的诊断：该文件被跳过，不影响其他文件。
fn log_skip(session_id: &SessionId, error: &io::Error) {
    agent_telemetry::event!(Debug, "skipped transcript file: read failed");
    tracing::debug!(
        target: LOG_TARGET,
        session_id = session_id.as_str(),
        "error.type" = crate::diagnostics::io_error_type(error),
        "skipped transcript file: read failed"
    );
}

#[cfg(test)]
#[path = "../../../tests/unit/codeagent/transcript_jsonl/lite/tests.rs"]
mod tests;
