//! 备份目录解析、`{hash}@v{n}` 命名、内容 hash 与逐行 diff（增删统计 + hunk 列表）。
//!
//! 备份名形如 `{hash}@v{n}`：`hash` 为备份内容（编辑前的文件内容）的 SHA-256 前 16 个十六进制
//! 字符，`n` 为同一路径的版本号（首次 v1，之后逐次 +1）。
//!
//! `changes` 的 JSON 形态：`{insertions, deletions, hunks:[{oldStart, oldLines, newStart, newLines,
//! lines}]}`，`lines` 是带 `" "` / `"-"` / `"+"` 前缀的逐行文本（unified diff 口径）。
//!
//! diff 算法用 `similar` 的 Myers（`Algorithm::Myers`）：它自带前后缀裁剪与 Git 风格的有界
//! 中间蛇搜索，输入再极端也只会给出**稍多余但正确**的编辑脚本，不会退化成「整文件重写」，也不
//! 需要本模块自己维护 V 数组与编辑距离上限。

use std::path::{Path, PathBuf};

use context_management_contracts::session::file_backup::DiffStats;
use core_contracts::SessionId;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use similar::{Algorithm, DiffTag, TextDiff};

/// 备份根目录的环境变量覆写。
pub const FILE_HISTORY_DIR_ENV: &str = "CODEAGENT3_FILE_HISTORY_DIR";
/// 备份根目录缺省名（与文件历史数据库同目录）。
const DEFAULT_ROOT_DIR: &str = "file-history";
/// 备份名中 hash 保留的十六进制字符数。
const HASH_HEX_LEN: usize = 16;
/// 备份名的版本分隔符。
const VERSION_SEPARATOR: char = '@';
/// 预览逐行 diff 的单元格预算：超出后不产出预览（预览是可选视图，宁可缺也不拖慢主流程）。
const DIFF_CELL_LIMIT: usize = 1_000_000;
/// hunk 上下文行数（unified diff 默认值）。
const HUNK_CONTEXT_LINES: usize = 3;

/// 一次编辑的逐行 diff：增删行数与 hunk 列表。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Changes {
    /// 新增行数。
    pub insertions: u32,
    /// 删除行数。
    pub deletions: u32,
    /// 逐 hunk 的 diff 明细。
    pub hunks: Vec<Hunk>,
}

/// 一个 diff hunk。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hunk {
    /// 旧文件起始行号（1 起）。
    pub old_start: u32,
    /// 旧文件覆盖行数。
    pub old_lines: u32,
    /// 新文件起始行号（1 起）。
    pub new_start: u32,
    /// 新文件覆盖行数。
    pub new_lines: u32,
    /// 带 `" "` / `"-"` / `"+"` 前缀的行。
    pub lines: Vec<String>,
}

/// 环境变量给出的备份根目录：未设置或只有空白时返回 `None`。
pub fn env_backup_root() -> Option<PathBuf> {
    match std::env::var(FILE_HISTORY_DIR_ENV) {
        Ok(dir) if !dir.trim().is_empty() => Some(PathBuf::from(dir.trim())),
        _ => None,
    }
}

/// 缺省备份根目录：与文件历史数据库同目录下的 [`DEFAULT_ROOT_DIR`]。
///
/// 生产上数据库落在 `<data-dir>/file_history.db`，因此缺省备份根目录是
/// **`<data-dir>/file-history`**（`<data-dir>` 缺省为 `~/.cac`）。备份与数据库同目录，进程重启
/// 或系统清理临时目录都不会丢；不落到系统临时目录，也不会被同一台上不同 data-dir 互相混淆。
pub fn default_backup_root(db_path: &Path) -> PathBuf {
    match db_path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.join(DEFAULT_ROOT_DIR),
        _ => std::env::temp_dir().join(DEFAULT_ROOT_DIR),
    }
}

/// 解析备份根目录：显式配置（插件输入或 Settings 键）> `CODEAGENT3_FILE_HISTORY_DIR` >
/// `<文件历史数据库所在目录>/file-history`。
///
/// 「显式配置」只由调用方传入：插件装配时把 `FileBackupConfig::backup_root` 与 Settings 里读到
/// 的 `fileHistoryDir` 合并后再调本函数，因此这里不需要知道配置来源。`db_path` 用来推导缺省
/// 根目录。相对路径按原样返回（由调用方在启动早期把相对路径固化成绝对路径），本函数不做工作
/// 目录解析。
pub fn resolve_backup_root(explicit: Option<&Path>, db_path: &Path) -> PathBuf {
    explicit
        .map(Path::to_path_buf)
        .or_else(env_backup_root)
        .unwrap_or_else(|| default_backup_root(db_path))
}

/// 只按环境变量与缺省值解析备份根目录（没有显式配置时的口径）。
pub fn backup_root(db_path: &Path) -> PathBuf {
    resolve_backup_root(None, db_path)
}

/// 会话备份目录：`<root>/<session_id>`。
///
/// 会话 ID 作为单个路径段使用，去掉路径分隔符与上跳片段，避免备份目录被目录穿越输入带出根目录。
pub fn session_backup_dir(root: &Path, session_id: &SessionId) -> PathBuf {
    let sanitized: String = session_id
        .as_str()
        .chars()
        .filter(|character| !matches!(character, '/' | '\\' | ':' | '\0'))
        .collect::<String>()
        .replace("..", "__");
    if sanitized.is_empty() {
        return root.join("unknown-session");
    }
    root.join(sanitized)
}

/// 文件内容的 hash 前缀：SHA-256 前 16 个十六进制字符。
pub fn content_hash(content: &[u8]) -> String {
    let digest = Sha256::digest(content);
    let hex = format!("{digest:x}");
    hex.chars().take(HASH_HEX_LEN).collect()
}

/// 组装 `{hash}@v{n}` 备份名。
pub fn backup_file_name(hash: &str, version: u32) -> String {
    format!("{hash}{VERSION_SEPARATOR}v{version}")
}

/// 从 `{hash}@v{n}` 备份名解析内容 hash；不是该格式时返回 `None`。
pub fn backup_hash(name: &str) -> Option<&str> {
    let (hash, suffix) = name.rsplit_once(VERSION_SEPARATOR)?;
    suffix
        .strip_prefix('v')
        .and_then(|version| version.parse::<u32>().ok())
        .map(|_| hash)
}

/// 从 `{hash}@v{n}` 备份名解析版本号；不是该格式时返回 `None`。
pub fn backup_version(name: &str) -> Option<u32> {
    name.rsplit_once(VERSION_SEPARATOR)?
        .1
        .strip_prefix('v')?
        .parse()
        .ok()
}

/// 当前 UTC 时间的 ISO 8601 表示（毫秒精度，`Z` 后缀）。
pub fn now_iso8601() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

/// 当前时间的 epoch 毫秒数。
pub fn now_epoch_ms() -> u64 {
    u64::try_from(chrono::Utc::now().timestamp_millis()).unwrap_or_default()
}

/// epoch 毫秒数转 ISO 8601；`0` 与越界值返回 `None`。
pub fn epoch_ms_to_iso8601(millis: u64) -> Option<String> {
    if millis == 0 {
        return None;
    }
    chrono::DateTime::from_timestamp_millis(i64::try_from(millis).ok()?)
        .map(|time| time.to_rfc3339_opts(chrono::SecondsFormat::Millis, true))
}

/// 把 I/O 错误压成诊断串：只保留错误类别与系统错误码，不带绝对路径与文件内容（日志/遥测口径）。
pub fn io_message(action: &str, error: &std::io::Error) -> String {
    match error.raw_os_error() {
        Some(code) => format!("{action} failed: kind={:?} os_error={code}", error.kind()),
        None => format!("{action} failed: kind={:?}", error.kind()),
    }
}

/// 解析 `changes` 列的 JSON；解析失败按「无变化」处理（历史行可能是旧格式）。
pub fn parse_changes(json: &str) -> Changes {
    serde_json::from_str(json).unwrap_or_default()
}

/// 逐行 diff 统计：`old` 为编辑前内容，`new` 为编辑后内容。
pub fn diff_stats(file_path: &Path, old: &[u8], new: &[u8]) -> DiffStats {
    let changes = changes_for(&String::from_utf8_lossy(old), &String::from_utf8_lossy(new));
    DiffStats {
        files_changed: vec![file_path.to_path_buf()],
        insertions: changes.insertions,
        deletions: changes.deletions,
    }
}

/// 逐行 diff：求编辑脚本，再把相邻变更按上下文窗口合成 hunk。
pub fn changes_for(old: &str, new: &str) -> Changes {
    let old_lines: Vec<&str> = old.lines().collect();
    let new_lines: Vec<&str> = new.lines().collect();
    if old_lines == new_lines {
        // 无变化：仍然写出结构（空 hunks），调用方不需要区分「没写」与「空」。
        return Changes::default();
    }
    build_hunks(&line_ops(&old_lines, &new_lines))
}

/// 生成编辑脚本：`similar` 的 Myers，把它的 `DiffOp` 摊平成逐行 `Op`。
///
/// `Replace` 段按「先删旧行、再插新行」摊平，与 unified diff 的输出顺序一致；后续
/// [`build_hunks`] 只认 `Equal` / `Delete` / `Insert` 三种操作。
fn line_ops<'a>(old: &[&'a str], new: &[&'a str]) -> Vec<Op<'a>> {
    let diff = TextDiff::configure()
        .algorithm(Algorithm::Myers)
        .diff_slices::<str>(old, new);
    let mut ops = Vec::with_capacity(old.len().saturating_add(new.len()));
    for op in diff.ops() {
        let (tag, old_range, new_range) = op.as_tag_tuple();
        match tag {
            DiffTag::Equal => ops.extend(old_range.map(|index| Op::Equal(old[index]))),
            DiffTag::Delete => ops.extend(old_range.map(|index| Op::Delete(old[index]))),
            DiffTag::Insert => ops.extend(new_range.map(|index| Op::Insert(new[index]))),
            DiffTag::Replace => {
                ops.extend(old_range.map(|index| Op::Delete(old[index])));
                ops.extend(new_range.map(|index| Op::Insert(new[index])));
            }
        }
    }
    ops
}

/// 快照预览保留每行的结束符（区分 CRLF、LF 和末行无换行）。先剔除两端不必展示
/// 的公共行，再沿用历史记录的 LCS 与 hunk 分组。超出预算时不把整文件误计为重写。
pub(super) fn preview_changes(old: &str, new: &str, cells: &mut usize) -> Option<Changes> {
    const MAX_LINES: usize = 32_768;
    let lines = |s: &str| {
        s.bytes()
            .filter(|&byte| byte == b'\n')
            .take(MAX_LINES + 1)
            .count()
    };
    if lines(old) > MAX_LINES || lines(new) > MAX_LINES {
        return None;
    }
    let before: Vec<_> = old.split_inclusive('\n').collect();
    let after: Vec<_> = new.split_inclusive('\n').collect();
    let common = before
        .iter()
        .zip(&after)
        .take_while(|(a, b)| a == b)
        .count();
    let start = common.saturating_sub(HUNK_CONTEXT_LINES);
    let suffix = before[common..]
        .iter()
        .rev()
        .zip(after[common..].iter().rev())
        .take_while(|(a, b)| a == b)
        .count()
        .saturating_sub(HUNK_CONTEXT_LINES);
    let left = &before[start..before.len() - suffix];
    let right = &after[start..after.len() - suffix];
    let cost = (left.len() + 1).saturating_mul(right.len() + 1);
    if cost > DIFF_CELL_LIMIT || cost > *cells {
        return None;
    }
    *cells -= cost;
    let mut changes = build_hunks(&line_ops(left, right));
    for hunk in &mut changes.hunks {
        hunk.old_start += to_u32(start);
        hunk.new_start += to_u32(start);
    }
    Some(changes)
}

/// 编辑脚本的一步。
enum Op<'a> {
    /// 两边都有的一行（保留上下文）。
    Equal(&'a str),
    /// 只在编辑前内容里的行。
    Delete(&'a str),
    /// 只在编辑后内容里的行。
    Insert(&'a str),
}

/// 把编辑脚本按上下文窗口合成 hunk。
fn build_hunks(ops: &[Op<'_>]) -> Changes {
    let mut old_positions = Vec::with_capacity(ops.len());
    let mut new_positions = Vec::with_capacity(ops.len());
    let (mut old_line, mut new_line) = (1u32, 1u32);
    for op in ops {
        old_positions.push(old_line);
        new_positions.push(new_line);
        match op {
            Op::Equal(_) => {
                old_line = old_line.saturating_add(1);
                new_line = new_line.saturating_add(1);
            }
            Op::Delete(_) => old_line = old_line.saturating_add(1),
            Op::Insert(_) => new_line = new_line.saturating_add(1),
        }
    }
    let changed: Vec<usize> = ops
        .iter()
        .enumerate()
        .filter(|(_, op)| !matches!(op, Op::Equal(_)))
        .map(|(index, _)| index)
        .collect();
    if changed.is_empty() {
        return Changes::default();
    }
    // 相邻变更之间的相同行超过两倍上下文时断成两个 hunk，否则合并。
    let merge_distance = 2 * HUNK_CONTEXT_LINES + 1;
    let mut groups: Vec<(usize, usize)> = Vec::new();
    for &index in &changed {
        match groups.last_mut() {
            Some((_, last)) if index <= *last + merge_distance => *last = index,
            _ => groups.push((index, index)),
        }
    }
    let mut hunks = Vec::with_capacity(groups.len());
    for (first, last) in groups {
        let start = first.saturating_sub(HUNK_CONTEXT_LINES);
        let end = (last + HUNK_CONTEXT_LINES).min(ops.len() - 1);
        let mut lines = Vec::new();
        let (mut old_lines, mut new_lines) = (0u32, 0u32);
        for op in &ops[start..=end] {
            match op {
                Op::Equal(text) => {
                    lines.push(format!(" {text}"));
                    old_lines += 1;
                    new_lines += 1;
                }
                Op::Delete(text) => {
                    lines.push(format!("-{text}"));
                    old_lines += 1;
                }
                Op::Insert(text) => {
                    lines.push(format!("+{text}"));
                    new_lines += 1;
                }
            }
        }
        hunks.push(Hunk {
            old_start: old_positions[start],
            old_lines,
            new_start: new_positions[start],
            new_lines,
            lines,
        });
    }
    let insertions = to_u32(ops.iter().filter(|op| matches!(op, Op::Insert(_))).count());
    let deletions = to_u32(ops.iter().filter(|op| matches!(op, Op::Delete(_))).count());
    Changes {
        insertions,
        deletions,
        hunks,
    }
}

/// `usize` → `u32` 的饱和转换（统计字段为 u32）。
fn to_u32(value: usize) -> u32 {
    u32::try_from(value).unwrap_or(u32::MAX)
}

#[cfg(test)]
#[path = "../../../tests/unit/codeagent/file_backup/backup_files.rs"]
mod tests;
