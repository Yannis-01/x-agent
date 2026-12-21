//! transcript-jsonl 的 `list_transcripts` 摘要扫描（lite）：遍历 `projects/*/*.jsonl`，为每个
//! 会话文件产出一条 [`TranscriptSummary`]，按 `updated_at` 降序返回。
//!
//! # 每个文件做什么
//! - **全文件遍历**：`BufReader::read_until` 逐行读取（单行可达数百 KB，不用会因非法 UTF-8
//!   出错的 `lines()`），每行 [`parse_record`]：成功的行累计记录数，其中类别为
//!   [`EntryType::TranscriptMessage`] 的行计入 `message_count`——这是**精确**值；同时记下首 / 末个
//!   可解析的 `timestamp`（任何记录类型，按文件顺序，不是最小 / 最大值），分别作为
//!   `created_at` / `updated_at`；一个都没有才取文件 mtime（毫秒）。
//! - **head 窗口**：文件开头至多 [`TAIL_WINDOW_BYTES`]，只用于 `first_prompt`：第一条
//!   `first-prompt` 条目的 `firstPrompt`；否则第一条 `type=user` 且 `isMeta != true` 的
//!   `message.content` 文本（字符串，或数组中首个文本块的 `text`；新文件以 `part_type` 判别，
//!   旧文件以 `type` 判别）。空字符串视为无。
//!   超过 [`PROMPT_TRUNCATE_LENGTH`]（200）个**字符**时截断并追加 `"…"`（按字符边界截，不按字节）。
//!   窗口只解析以 `\n` 结尾的完整行；首条提示在窗口之外时为 `None`。
//!   （设计稿里的 tail 窗口原本用于取末个时间戳；计数遍历既然已经读完整个文件，时间戳直接
//!   取自遍历，比窗口更精确，tail 窗口因此不再读取。）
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
    EntryRecord, EntryType, EntryValue, SubSessionSummary, TranscriptError, TranscriptSummary,
};
use core_contracts::SessionId;
use serde_json::Value;
use tokio::task::spawn_blocking;

use super::format::{
    IS_META, MESSAGE, RecordKind, TYPE, entry_timestamp_millis, entry_type, parse_record,
    record_kind, split_lines,
};
use super::layout::{Layout, SUBAGENTS_DIR, validate_session_id};
use super::raw_scan::{plain_string, skip_json_value, skip_ws};
use super::time::parse_iso8601_millis;

const LOG_TARGET: &str = "codeagent_transcript_jsonl";

/// head 窗口大小（设计稿常量 `TAIL_WINDOW = 64KB`，沿用其名；tail 窗口的角色已由全文件遍历的
/// 精确时间戳取代，见模块文档）。
pub const TAIL_WINDOW_BYTES: u64 = 64 * 1024;

/// `first_prompt` 的最大字符数（设计稿 `PROMPT_TRUNCATE_LENGTH = 200`）；超过时截断并追加 `"…"`。
pub const PROMPT_TRUNCATE_LENGTH: usize = 200;

/// `first-prompt` 条目的提示字段。
const FIRST_PROMPT: &str = "firstPrompt";
/// `message.content` 字段。
const CONTENT: &str = "content";
/// 内容块的判别字段，以及文本块的取值与其 `text` 字段。
const TEXT_BLOCK: &str = "text";
const TEXT: &str = "text";
/// 用户消息的磁盘 `type`。
const USER: &str = "user";
/// 子代理转录文件的文件名前缀。
const AGENT_PREFIX: &str = "agent-";

/// 扫描 `layout.projects_root()` 下的 `*/*.jsonl`，返回按 `updated_at` 降序的会话摘要；
/// `limit` 为返回条数上限。失败语义见模块文档。
///
/// 目录遍历与文件读取都在阻塞线程池上进行；必须在 tokio 运行时内调用。
pub async fn scan_summaries(
    layout: &Layout,
    limit: Option<u32>,
) -> Result<Vec<TranscriptSummary>, TranscriptError> {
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
) -> Result<Vec<TranscriptSummary>, TranscriptError> {
    // 先 stat 再 read_dir：不依赖各平台对「路径是文件」报什么错误类别。
    match fs::metadata(projects_root) {
        Ok(metadata) if metadata.is_dir() => {}
        Ok(_) => return Err(scan_error(projects_root, "not a directory")),
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(scan_error(projects_root, &error)),
    }
    let mut scanned: Vec<(PathBuf, TranscriptSummary)> = Vec::new();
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
    scanned.sort_by(|(a_path, a), (b_path, b)| {
        b.updated_at
            .cmp(&a.updated_at)
            .then_with(|| a.session_id.cmp(&b.session_id))
            .then_with(|| a_path.cmp(b_path))
    });
    let mut summaries: Vec<TranscriptSummary> =
        scanned.into_iter().map(|(_, summary)| summary).collect();
    if let Some(limit) = limit {
        summaries.truncate(limit as usize);
    }
    Ok(summaries)
}

/// 扫描一个项目目录下的会话文件，把成功的摘要连同路径追加到 `scanned`；目录不可读 → `Err`
/// （结果将不完整）。非会话文件与扫描失败的文件跳过（已记 `debug`）。
fn scan_project_dir(
    dir: &Path,
    scanned: &mut Vec<(PathBuf, TranscriptSummary)>,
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
            tracing::debug!(
                target: LOG_TARGET,
                path = %path.display(),
                "skipped non-session file: file name is not a session id"
            );
            continue;
        }
        if let Some(summary) = scan_file(&path, &session_id) {
            scanned.push((path, summary));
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
) -> Result<Vec<SubSessionSummary>, TranscriptError> {
    let projects_root = layout.projects_root().to_path_buf();
    spawn_blocking(move || scan_sub_root(&projects_root, limit))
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
        if path.is_dir() {
            scan_sub_project_dir(&path, &mut scanned)?;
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
        let subagents = session_dir.join(SUBAGENTS_DIR);
        let files = match fs::read_dir(&subagents) {
            Ok(files) => files,
            Err(error) if error.kind() == ErrorKind::NotFound => continue,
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
    }
    Ok(())
}

/// 子代理转录文件的主干：`agent-{会话 ID}.jsonl` 里的会话 ID。
fn agent_stem(path: &Path) -> Option<&str> {
    session_stem(path)?.strip_prefix(AGENT_PREFIX)
}

/// 扫描单个会话文件；任何 IO 错误，或非空却无一行可解析（损坏）→ `None`（已记 `debug`）。
fn scan_file(path: &Path, session_id: &SessionId) -> Option<TranscriptSummary> {
    let mut file = File::open(path)
        .map_err(|error| log_skip(path, &error))
        .ok()?;
    let metadata = file
        .metadata()
        .map_err(|error| log_skip(path, &error))
        .ok()?;
    let size = metadata.len();
    // 刚打开的句柄位于开头：顺序读完整个文件——精确计数，并顺带记下首 / 末个可解析时间戳。
    let stats = count_file(BufReader::new(&mut file))
        .map_err(|error| log_skip(path, &error))
        .ok()?;
    if stats.records == 0 && size > 0 {
        tracing::debug!(
            target: LOG_TARGET,
            path = %path.display(),
            size,
            "skipped transcript file: no parseable record"
        );
        return None;
    }
    let head = read_head(&mut file, size)
        .map_err(|error| log_skip(path, &error))
        .ok()?;
    let head = parse_window(&head);
    let mtime = mtime_millis(&metadata);
    Some(TranscriptSummary {
        session_id: session_id.clone(),
        file_size: size,
        message_count: stats.messages,
        first_prompt: first_prompt(&head),
        created_at: stats.first_timestamp.unwrap_or(mtime),
        updated_at: stats.last_timestamp.unwrap_or(mtime),
    })
}

/// 读取 head 窗口：文件开头至多 [`TAIL_WINDOW_BYTES`] 字节（文件不超过窗口大小时即整个文件）。
fn read_head(file: &mut File, size: u64) -> io::Result<Vec<u8>> {
    read_at(file, 0, size.min(TAIL_WINDOW_BYTES))
}

/// 从 `start` 起最多读 `len` 字节。文件在此期间被截短时读到多少算多少，不报错。
fn read_at(file: &mut File, start: u64, len: u64) -> io::Result<Vec<u8>> {
    file.seek(SeekFrom::Start(start))?;
    let mut bytes = Vec::with_capacity(len as usize);
    file.take(len).read_to_end(&mut bytes)?;
    Ok(bytes)
}

/// 窗口内的完整行逐行解析为记录；空行 / 损坏行 / 类别未知的行丢弃，末尾半行已被 [`split_lines`] 丢弃。
fn parse_window(bytes: &[u8]) -> Vec<EntryRecord> {
    let (lines, _) = split_lines(bytes);
    lines
        .iter()
        .filter_map(|line| parse_record(line, 0))
        .collect()
}

/// 全文件遍历的统计：可解析记录总数、其中 [`EntryType::TranscriptMessage`] 的条数、首 / 末个
/// 可解析的 `timestamp`（按文件顺序，任何记录类型）。
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct FileStats {
    records: u64,
    messages: u64,
    first_timestamp: Option<u64>,
    last_timestamp: Option<u64>,
}

/// 顺序读完 `reader`（应位于文件开头）统计 [`FileStats`]。单行可达数百 KB：用 `read_until` 读进
/// 复用的缓冲；没有 `\n` 结尾的末行仍作为一行参与解析。
/// 已登记会话恢复摘要用：只读文件 head 窗口（最多 64KiB）提取 `first_prompt`，不做全文件计数扫描。
pub(crate) fn head_prompt_for_path(path: &Path) -> Option<String> {
    let mut file = File::open(path).ok()?;
    let size = file.metadata().ok()?.len();
    let head = read_head(&mut file, size).ok()?;
    let parsed = parse_window(&head);
    first_prompt(&parsed)
}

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

/// 一条记录贡献的消息数：消息条目 1 条；操作条目按内联消息数计；其余 0。
pub(crate) fn message_count(entry: &EntryValue) -> u64 {
    match record_kind(entry) {
        Some(RecordKind::Message) => 1,
        Some(RecordKind::Op) => entry
            .get("op")
            .and_then(|op| op.get("with"))
            .and_then(Value::as_array)
            .map_or(0, |with| with.len() as u64),
        Some(RecordKind::Branch | RecordKind::Metadata) | None => 0,
    }
}

/// head 窗口内的首条提示：先找 `first-prompt` 条目，没有再取首条非旁路 user 的文本；截断见
/// [`truncate_prompt`]。两者都没有 → `None`。
fn first_prompt(head: &[EntryRecord]) -> Option<String> {
    let entries = || head.iter().map(|record| &record.entry);
    let text = entries()
        .find_map(first_prompt_entry_text)
        .or_else(|| entries().find_map(user_prompt_text))?;
    Some(truncate_prompt(text))
}

/// `first-prompt` 条目的 `firstPrompt`（须为非空字符串）；不是该条目、字段缺失、非字符串或为空 → `None`。
fn first_prompt_entry_text(entry: &EntryValue) -> Option<&str> {
    if entry_type(entry) != Some(EntryType::FirstPrompt) {
        return None;
    }
    non_empty(entry.get(FIRST_PROMPT)?.as_str()?)
}

/// `type=user` 且 `isMeta != true` 的 `message.content` 文本：字符串，或数组中首个文本块的 `text`
/// （块以 `type` 判别）；`isMeta` 只有恰好为 `true` 才算旁路。
/// content 为其他形状（例如只有 `tool_result` 块的工具结果）、或文本为空 → `None`。
fn user_prompt_text(entry: &EntryValue) -> Option<&str> {
    if entry.get(TYPE)?.as_str()? != USER
        || entry.get(IS_META).and_then(Value::as_bool) == Some(true)
    {
        return None;
    }
    let content = entry.get(MESSAGE)?.get(CONTENT)?;
    let text = match content {
        Value::String(text) => Some(text.as_str()),
        Value::Array(blocks) => blocks
            .iter()
            .find(|block| block.get(TYPE).and_then(Value::as_str) == Some(TEXT_BLOCK))
            .and_then(|block| block.get(TEXT))
            .and_then(Value::as_str),
        _ => None,
    }?;
    non_empty(text)
}

/// 空字符串视为无。
fn non_empty(text: &str) -> Option<&str> {
    (!text.is_empty()).then_some(text)
}

/// 超过 [`PROMPT_TRUNCATE_LENGTH`] 个字符时截到该长度并追加 `"…"`；否则原样复制。
/// 按字符边界截（`char_indices` 给出第 N+1 个字符的字节偏移），不会切在多字节字符中间。
fn truncate_prompt(prompt: &str) -> String {
    match prompt.char_indices().nth(PROMPT_TRUNCATE_LENGTH) {
        Some((offset, _)) => format!("{}…", &prompt[..offset]),
        None => prompt.to_owned(),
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
fn log_skip(path: &Path, error: &io::Error) {
    tracing::debug!(
        target: LOG_TARGET,
        path = %path.display(),
        error = %error,
        "skipped transcript file: read failed"
    );
}

#[cfg(test)]
#[path = "../../../tests/unit/codeagent/transcript_jsonl/lite/tests.rs"]
mod tests;
