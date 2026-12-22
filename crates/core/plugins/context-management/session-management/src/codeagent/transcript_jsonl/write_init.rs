//! 写侧初始化扫描：为首次追加重建修订号与已落盘 uuid 索引。
//!
//! 旧实现直接复用 [`super::load::LoadCache::load`]，把整份转录解析成 `Vec<EntryRecord>` 并留在
//! 缓存里；写侧初始化只需要「格式版本、分支指针、最大修订号、uuid → 首个修订号」这几项，
//! 大转录下完整记录树是纯浪费（1 GB 转录约多占数 GB 内存和多花数十秒）。这里分块流式扫描，
//! 现代行只读行首的 `type` / `uuid` / `revision`，不再为每行构造并保留整棵 `Value`。

use std::collections::BTreeSet;
use std::fs::{self, File};
use std::io::{ErrorKind, Read};
use std::path::Path;
use std::time::SystemTime;

use context_management_contracts::transcript::EntryTypeExt;
use context_management_contracts::transcript::transcript::{EntryRecord, EntryType, Revision};
use serde_json::Value;

use super::format::{
    BranchHead, RecordKind, RevisionSource, UUID, branch_head, entry_message_count, format_version,
    parse_record_with_revision_source, record_kind,
};
use super::identity::IdentityState;
use super::load::{READ_CHUNK_BYTES, STREAMING_THRESHOLD_BYTES};
use super::raw_scan::{parse_u64, plain_string, skip_json_value, skip_ws};
use super::uuid_bloom::UuidBloom;

const LOG_TARGET: &str = "codeagent_transcript_jsonl";

/// 写侧初始化需要从盘上重建的状态。
pub(super) struct WriteInit {
    pub(super) format: Option<u64>,
    pub(super) branch: Option<BranchHead>,
    pub(super) read_failed: bool,
    pub(super) has_records: bool,
    /// 下一条待分配的修订号（与 `LoadedTranscript::revision` 同义）。
    pub(super) revision: Revision,
    /// 截至盘上最后一条记录的累积消息数（写入端逐条写进内部字段 `msg_count`）。
    pub(super) message_count: u64,
    pub(super) identity: IdentityState,
    /// 是否已经建立完整 uuid 去重索引（仅测试/兼容字段保留；生产不再建立全量索引）。
    pub(super) identity_loaded: bool,
    /// 历史 uuid 的 Bloom 预筛；`bloom_loaded` 为真时可用于 O(1) 排除不存在的 uuid。
    pub(super) bloom: UuidBloom,
    pub(super) bloom_loaded: bool,
}

/// 文件身份快照：只有大小与 mtime 都没变，复用读路径算出的写侧初始化状态才安全。
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct WriteStamp {
    size: u64,
    mtime: Option<SystemTime>,
}

impl WriteStamp {
    pub(super) fn new(size: u64, mtime: Option<SystemTime>) -> Self {
        Self { size, mtime }
    }

    pub(super) fn of(path: &Path) -> Option<Self> {
        fs::metadata(path).ok().map(|metadata| Self {
            size: metadata.len(),
            mtime: metadata.modified().ok(),
        })
    }

    pub(super) fn matches(&self, path: &Path) -> bool {
        Self::of(path).as_ref() == Some(self)
    }
}

impl WriteInit {
    fn empty(read_failed: bool) -> Self {
        Self {
            format: None,
            branch: None,
            read_failed,
            has_records: false,
            revision: 0,
            message_count: 0,
            identity: IdentityState::default(),
            identity_loaded: false,
            bloom: UuidBloom::default(),
            bloom_loaded: false,
        }
    }
}

/// 从一次完整的正向读得到的记录重建写侧初始化状态：无需再读一遍文件。
///
/// 只适用于现代、非分支转录（行内修订号与文件顺序的修订号一致，且不含分支指针）。
pub(super) fn from_records(records: &[EntryRecord], format: Option<u64>) -> WriteInit {
    let mut max_revision: Option<Revision> = None;
    let mut message_count = 0_u64;
    let mut bloom = UuidBloom::for_records(records.len());
    for record in records {
        max_revision = Some(max_revision.map_or(record.revision, |max| max.max(record.revision)));
        message_count = message_count.saturating_add(entry_message_count(&record.entry));
        bloom.add_entry(&record.entry);
    }
    WriteInit {
        format,
        branch: None,
        read_failed: false,
        has_records: !records.is_empty(),
        revision: max_revision.map_or(0, |revision| revision.saturating_add(1)),
        message_count,
        identity: IdentityState::default(),
        identity_loaded: false,
        bloom,
        bloom_loaded: true,
    }
}


/// 在阻塞线程池外调用：读取并扫描整份转录，返回写侧初始化状态。结果不缓存，也不保留记录。
pub(super) async fn scan(path: std::path::PathBuf) -> WriteInit {
    match tokio::task::spawn_blocking(move || scan_blocking(&path)).await {
        Ok(init) => init,
        Err(_) => WriteInit::empty(true),
    }
}

/// 按目标显式 uuid 精确扫描历史，返回首个匹配修订号（仅 Bloom 命中时执行）。
///
/// 读取失败或扫描任务异常必须作为错误返回，不能当成“历史不存在”，否则会重复写入显式 uuid。
pub(super) async fn find_uuid(
    path: std::path::PathBuf,
    target: String,
) -> Result<Option<Revision>, ()> {
    tokio::task::spawn_blocking(move || scan_target_blocking(&path, &target))
        .await
        .map_err(|_| ())?
}

fn scan_target_blocking(path: &Path, target: &str) -> Result<Option<Revision>, ()> {
    let size = fs::metadata(path).map_err(|_| ())?.len();
    let mut file = File::open(path).map_err(|_| ())?;
    let mut state = ScanState {
        target: Some(target.to_owned()),
        collect_bloom: false,
        ..ScanState::default()
    };
    if let Ok(bytes) = fs::read(path) {
        collect_explicit_revisions(&bytes[..complete_len(&bytes)], &mut state);
    }
    let failed = if size > STREAMING_THRESHOLD_BYTES {
        scan_streaming(&mut file, &mut state)
    } else {
        scan_whole(&mut file, &mut state)
    };
    if failed {
        return Err(());
    }
    Ok(state.target_found)
}

fn scan_blocking(path: &Path) -> WriteInit {
    scan_blocking_impl(path, false)
}

fn scan_blocking_impl(path: &Path, collect_identity: bool) -> WriteInit {
    let size = match fs::metadata(path) {
        Ok(metadata) => metadata.len(),
        Err(error) if error.kind() == ErrorKind::NotFound => return WriteInit::empty(false),
        Err(error) => {
            agent_telemetry::event!(
                Warn,
                "transcript stat failed before write init; refusing to initialize write state",
            );
            tracing::warn!(
                target: LOG_TARGET,
                { "error.type" = crate::diagnostics::io_error_type(&error) },
                "transcript stat failed before write init; refusing to initialize write state"
            );
            return WriteInit::empty(true);
        }
    };
    let mut file = match File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == ErrorKind::NotFound => return WriteInit::empty(false),
        Err(error) => {
            agent_telemetry::event!(
                Warn,
                "transcript open failed before write init; refusing to initialize write state",
            );
            tracing::warn!(
                target: LOG_TARGET,
                { "error.type" = crate::diagnostics::io_error_type(&error) },
                "transcript open failed before write init; refusing to initialize write state"
            );
            return WriteInit::empty(true);
        }
    };
    let mut state = ScanState {
        collect_identity,
        collect_bloom: true,
        bloom: UuidBloom::for_file_len(size),
        ..ScanState::default()
    };
    // 第一遍只收集显式修订号；第二遍才分配位置编号（与读取路径两遍口径一致）。
    if let Ok(bytes) = fs::read(path) {
        collect_explicit_revisions(&bytes[..complete_len(&bytes)], &mut state);
    }
    let read_failed = if size > STREAMING_THRESHOLD_BYTES {
        scan_streaming(&mut file, &mut state)
    } else {
        scan_whole(&mut file, &mut state)
    };
    WriteInit {
        format: state.format,
        branch: state.branch,
        read_failed,
        has_records: state.records > 0,
        revision: state
            .max_revision
            .map_or(0, |revision| revision.saturating_add(1)),
        message_count: state.message_count,
        identity: state.identity,
        identity_loaded: collect_identity,
        bloom: state.bloom,
        bloom_loaded: true,
    }
}

fn log_read_failure(error: &std::io::Error) {
    agent_telemetry::event!(
        Warn,
        "transcript read failed before write init; keeping records parsed so far",
    );
    tracing::warn!(
        target: LOG_TARGET,
        { "error.type" = crate::diagnostics::io_error_type(error) },
        "transcript read failed before write init; keeping records parsed so far"
    );
}

fn scan_whole(file: &mut File, state: &mut ScanState) -> bool {
    let mut bytes = Vec::new();
    if let Err(error) = file.read_to_end(&mut bytes) {
        log_read_failure(&error);
        return true;
    }
    let complete = complete_len(&bytes);
    for line in bytes[..complete].split(|byte| *byte == b'\n') {
        process_line(strip_cr(line), state);
    }
    false
}

fn scan_streaming(file: &mut File, state: &mut ScanState) -> bool {
    let mut carry: Vec<u8> = Vec::new();
    let mut chunk = vec![0_u8; READ_CHUNK_BYTES];
    loop {
        let read = match file.read(&mut chunk) {
            Ok(0) => break,
            Ok(read) => read,
            Err(error) if error.kind() == ErrorKind::Interrupted => continue,
            Err(error) => {
                log_read_failure(&error);
                return true;
            }
        };
        if carry.is_empty() {
            let complete = complete_len(&chunk[..read]);
            process_lines(&chunk[..complete], state);
            carry.extend_from_slice(&chunk[complete..read]);
        } else {
            carry.extend_from_slice(&chunk[..read]);
            let complete = complete_len(&carry);
            process_lines(&carry[..complete], state);
            carry.drain(..complete);
        }
    }
    false
}

fn complete_len(buf: &[u8]) -> usize {
    buf.iter()
        .rposition(|&byte| byte == b'\n')
        .map_or(0, |newline| newline + 1)
}

fn process_lines(body: &[u8], state: &mut ScanState) {
    if body.is_empty() {
        return;
    }
    for line in body.split(|byte| *byte == b'\n') {
        process_line(strip_cr(line), state);
    }
}

fn strip_cr(line: &[u8]) -> &[u8] {
    match line.last() {
        Some(b'\r') => &line[..line.len() - 1],
        _ => line,
    }
}

#[derive(Default)]
struct ScanState {
    collect_identity: bool,
    collect_bloom: bool,
    bloom: UuidBloom,
    target: Option<String>,
    target_found: Option<Revision>,
    records: u64,
    message_count: u64,
    first_is_branch: bool,
    format: Option<u64>,
    branch: Option<BranchHead>,
    max_revision: Option<Revision>,
    /// 行内显式修订号（磁盘事实）。位置编号必须避开它们，读取与写入两侧同口径。
    explicit_revisions: BTreeSet<Revision>,
    identity: IdentityState,
}

/// 预扫一遍，收集所有行内显式修订号（磁盘事实）。
///
/// 位置编号必须避开**整份文件**的显式编号（包括后面记录的编号），与读取路径
/// `load::ensure_fallback_revisions_are_unique` 同口径；只看此前记录会让补号与后一条
/// 显式编号重号（MR906-016）。现代行走行首快扫，其余行回退完整解析只取修订号。
fn collect_explicit_revisions(body: &[u8], state: &mut ScanState) {
    for line in body.split(|byte| *byte == b'\n') {
        let line = strip_cr(line);
        if line.iter().all(u8::is_ascii_whitespace) {
            continue;
        }
        let revision = match scan_modern_line(line) {
            Some(scanned) => Some(scanned.revision),
            None => parse_record_with_revision_source(line, 0)
                .filter(|(_, source)| *source != RevisionSource::Fallback)
                .map(|(record, _)| record.revision),
        };
        if let Some(revision) = revision {
            state.explicit_revisions.insert(revision);
        }
    }
}

fn process_line(line: &[u8], state: &mut ScanState) {
    // 首条可解析记录必须完整解析（格式版本与分支指针只在第一条上），之后的现代行走行首快扫。
    if state.records > 0 {
        if let Some(scanned) = scan_modern_line(line) {
            // 显式修订号是磁盘事实，原样保留（分支指针只影响按位置推算的编号）。
            let revision = scanned.revision;
            state.records += 1;
            state.message_count = state.message_count.saturating_add(scanned.message_count);
            state.max_revision = Some(state.max_revision.map_or(revision, |max| max.max(revision)));
            if let Some(uuid) = scanned.uuid {
                if state.collect_bloom {
                    state.bloom.add_uuid(&uuid);
                }
                if state.target.as_deref() == Some(uuid.as_str()) && state.target_found.is_none() {
                    state.target_found = Some(revision);
                }
                if state.collect_identity {
                    state.identity.insert_first(&uuid, revision);
                }
            }
            return;
        }
    }
    // 与读取路径同口径：
    // * 位置编号（含分支指针的文件位置）先扣除指针位；
    // * 再与“已读最大修订号 + 1”取较大值，并避开整份文件的显式编号；
    // * 显式编号是磁盘事实，原样保留，不扣位（MR906-017）。
    let positional = if state.first_is_branch {
        state.records.saturating_sub(1)
    } else {
        state.records
    };
    let mut fallback = positional.max(state.max_revision.map_or(0, |max| max.saturating_add(1)));
    while state.explicit_revisions.contains(&fallback) {
        fallback = fallback.saturating_add(1);
    }
    let Some((record, revision_source)) = parse_record_with_revision_source(line, fallback) else {
        return;
    };
    let kind = record_kind(&record.entry);
    let is_branch = kind == Some(RecordKind::Branch);
    let mut revision = record.revision;
    if state.records == 0 {
        state.first_is_branch = is_branch;
        state.format = format_version(&record.entry);
        if is_branch {
            revision = 0;
        }
    }
    let _ = revision_source;
    if state.branch.is_none() {
        state.branch = branch_head(&record.entry);
    }
    state.records += 1;
    state.message_count = state
        .message_count
        .saturating_add(entry_message_count(&record.entry));
    if !is_branch {
        state.max_revision = Some(state.max_revision.map_or(revision, |max| max.max(revision)));
    }
    if let Some(uuid) = record
        .entry
        .get(UUID)
        .and_then(Value::as_str)
        .filter(|uuid| !uuid.is_empty())
    {
        if state.collect_bloom {
            state.bloom.add_uuid(uuid);
        }
        if state.target.as_deref() == Some(uuid) && state.target_found.is_none() {
            state.target_found = Some(revision);
        }
        if state.collect_identity {
            state.identity.insert_first(uuid, revision);
        }
    }
}

struct ScannedLine {
    revision: Revision,
    uuid: Option<String>,
    message_count: u64,
}

/// 现代行的行首快扫：`type` 在最前，`uuid`、`timestamp` 与 `revision` 都在行首字段区。
///
/// 只有确认 `type` 属于已知的非分支条目、`uuid` 与 `revision` 都以写入端形状出现时才
/// 返回 `Some`；其余行（旧格式、分支指针、未知类别、转义键、缺失修订号）返回 `None` 交回完整解析。
fn scan_modern_line(line: &[u8]) -> Option<ScannedLine> {
    if line.last() != Some(&b'}') {
        return None;
    }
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
    let message_count = fast_line_message_count(disk_type)?;
    let mut at = skip_ws(line, next);
    let mut uuid: Option<String> = None;
    let mut uuid_seen = false;
    let mut modern_revision: Option<Revision> = None;
    loop {
        // 快扫不能凭旧键下结论：同一行里旧键可能排在现代键之前，遇到旧键即回退完整解析，
        // 由它统一执行“现代键优先”的规则；只有读到现代键且 uuid 已知时才能提前返回。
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
            b"uuid" => {
                let (value, next) = plain_string(line, at)?;
                uuid = std::str::from_utf8(value)
                    .ok()
                    .filter(|text| !text.is_empty())
                    .map(str::to_owned);
                uuid_seen = true;
                at = skip_ws(line, next);
            }
            b"revision" => {
                if modern_revision.is_some() {
                    return None;
                }
                let (value, next) = parse_u64(line, at)?;
                modern_revision = Some(value);
                at = skip_ws(line, next);
            }
            // 旧键行交给完整解析：它可能同时带现代键，优先级必须由完整解析统一裁决。
            b"_codeagentRevision" => return None,
            b"message" | b"content" => return None,
            _ => {
                at = skip_json_value(line, at)?;
                at = skip_ws(line, at);
            }
        }
        if uuid_seen && modern_revision.is_some() {
            return Some(ScannedLine {
                revision: modern_revision.unwrap_or_default(),
                uuid,
                message_count,
            });
        }
    }
}

/// 行首快扫能直接确定的消息贡献；`system`、`attachment`（可能带 metadata-change 子类型）与
/// 操作条目要按子类型 / 内联载荷计数，返回 `None` 交回完整解析，避免与
/// [`entry_message_count`] 口径不一致。
fn fast_line_message_count(disk_type: &[u8]) -> Option<u64> {
    let Ok(disk_type) = std::str::from_utf8(disk_type) else {
        return None;
    };
    if matches!(
        disk_type,
        "branch" | "system" | "attachment" | "operation" | "op"
    ) {
        return None;
    }
    let entry_type = EntryType::from_disk(disk_type, None)?;
    Some(u64::from(entry_type == EntryType::TranscriptMessage))
}

#[cfg(test)]
#[path = "../../../tests/unit/codeagent/transcript_jsonl/write_init/tests.rs"]
mod tests;
