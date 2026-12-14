//! 指定消息的只读差异。基线取自该消息起第一次编辑前的文件，另一侧是会话当前工作目录。

mod read;

use super::backup_files::{Changes, backup_hash, content_hash, io_message, preview_changes};
use super::store::DiffInput;
use context_management_contracts::session::file_backup::FileHistoryError;
use std::fmt::Write;
use std::fs::File;
use std::io::{self, Read};
use std::path::Path;

// 单文件、整次请求、LCS 计算量和返回正文分别设限。超限时保留文件状态，不发半截 patch。
const MAX_FILE_BYTES: usize = 1 << 20;
const MAX_READ_BYTES: usize = 32 << 20;
const MAX_PATCH_BYTES: usize = 2 << 20;
const MAX_DIFF_CELLS: usize = 8_000_000;

#[derive(Debug)]
pub(crate) struct MessageDiffFile {
    pub path: String,
    pub status: &'static str,
    pub additions: Option<u32>,
    pub deletions: Option<u32>,
    pub patch: Option<String>,
    pub is_binary: bool,
    pub is_large_file: bool,
    pub is_truncated: bool,
}

enum Image {
    Missing,
    Content(Vec<u8>),
    Limited(File, u64),
}

impl Image {
    fn large(&self) -> bool {
        matches!(self, Self::Limited(_, len) if *len > MAX_FILE_BYTES as u64)
    }
}

fn image(root: &Path, relative: &Path, budget: &mut usize) -> io::Result<Option<Image>> {
    let file = match read::open(root, relative) {
        Ok(Some(file)) => file,
        Ok(None) => return Ok(None),
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Some(Image::Missing)),
        Err(e) => return Err(e),
    };
    let limit = MAX_FILE_BYTES.min(*budget);
    let size = file.metadata()?.len();
    if size > limit as u64 {
        return Ok(Some(Image::Limited(file, size)));
    }
    let mut bytes = Vec::new();
    file.take(limit as u64 + 1).read_to_end(&mut bytes)?;
    *budget = budget.saturating_sub(bytes.len());
    if bytes.len() as u64 != size {
        return Err(io::Error::other("file changed during message diff"));
    }
    Ok(Some(Image::Content(bytes)))
}

// 大文件不参与逐行 diff。长度相同时在总读取预算内逐块比较，避免把改后又还原的文件
// 当成变更。文件过大无法确认相等时保留截断标志和文件名，不返回猜算的统计。
fn unchanged(before: &Image, after: &Image, budget: &mut usize) -> io::Result<bool> {
    match (before, after) {
        (Image::Missing, Image::Missing) => Ok(true),
        (Image::Content(a), Image::Content(b)) => Ok(a == b),
        (Image::Limited(a, size), Image::Limited(b, other)) if size == other => {
            let (mut a, mut b) = (a, b);
            let mut remaining = *size;
            let mut left = [0u8; 8192];
            let mut right = [0u8; 8192];
            while remaining > 0 {
                let len = remaining.min(left.len() as u64) as usize;
                if *budget < 2 * len {
                    return Ok(false);
                }
                *budget -= 2 * len;
                a.read_exact(&mut left[..len])?;
                b.read_exact(&mut right[..len])?;
                if left[..len] != right[..len] {
                    return Ok(false);
                }
                remaining -= len as u64;
            }
            Ok(true)
        }
        _ => Ok(false),
    }
}

fn baseline(dir: &Path, input: &DiffInput, budget: &mut usize) -> Result<Image, FileHistoryError> {
    if input.created {
        return Ok(Image::Missing);
    }
    let name = &input.backup_file_name;
    let Some(hash) = backup_hash(name)
        .filter(|hash| hash.len() == 16 && hash.bytes().all(|b| b.is_ascii_hexdigit()))
    else {
        return Err(FileHistoryError::Io(
            "invalid file history reference".into(),
        ));
    };
    let original = image(dir, Path::new(name), budget)
        .map_err(|e| FileHistoryError::Io(io_message("read file history backup", &e)))?;
    match original {
        Some(Image::Content(bytes)) if content_hash(&bytes) == hash => Ok(Image::Content(bytes)),
        Some(image @ Image::Limited(..)) => Ok(image),
        _ => Err(FileHistoryError::Io(
            "file history backup unavailable".into(),
        )),
    }
}

pub(super) fn compare(
    cwd: &Path,
    backup_dir: &Path,
    inputs: Vec<DiffInput>,
    include_patch: bool,
) -> Result<Vec<MessageDiffFile>, FileHistoryError> {
    if inputs.is_empty() {
        return Ok(Vec::new());
    }
    if !cwd.is_absolute() || !cwd.is_dir() {
        return Err(FileHistoryError::Io("session directory unavailable".into()));
    }
    let mut read_budget = MAX_READ_BYTES;
    let mut patch_budget = MAX_PATCH_BYTES;
    let mut cells = MAX_DIFF_CELLS;
    let mut files = Vec::new();
    for input in inputs {
        let Some(relative) = read::relative(&input.file_path, cwd) else {
            continue;
        };
        let Some(current) = image(cwd, relative, &mut read_budget)
            .map_err(|e| FileHistoryError::Io(io_message("read edited file", &e)))?
        else {
            continue;
        };
        let old = baseline(backup_dir, &input, &mut read_budget)?;
        if unchanged(&old, &current, &mut read_budget)
            .map_err(|e| FileHistoryError::Io(io_message("compare file history", &e)))?
        {
            continue;
        }
        let status = match (&old, &current) {
            (Image::Missing, _) => "added",
            (_, Image::Missing) => "deleted",
            _ => "modified",
        };
        let mut entry = MessageDiffFile {
            path: relative
                .iter()
                .map(|part| part.to_string_lossy())
                .collect::<Vec<_>>()
                .join("/"),
            status,
            additions: None,
            deletions: None,
            patch: None,
            is_binary: false,
            is_large_file: old.large() || current.large(),
            is_truncated: false,
        };
        if matches!(old, Image::Limited(..)) || matches!(current, Image::Limited(..)) {
            entry.is_truncated = true;
        } else if let (Some(before), Some(after)) = (text(&old), text(&current)) {
            if let Some(changes) = preview_changes(before, after, &mut cells) {
                entry.additions = Some(changes.insertions);
                entry.deletions = Some(changes.deletions);
                if include_patch {
                    let patch = unified_patch(&entry.path, status, &changes);
                    if patch.len() <= patch_budget {
                        patch_budget -= patch.len();
                        entry.patch = Some(patch);
                    } else {
                        entry.is_truncated = true;
                    }
                }
            } else {
                entry.is_truncated = true;
            }
        } else {
            entry.is_binary = true;
        }
        files.push(entry);
    }
    files.sort_unstable_by(|a, b| a.path.cmp(&b.path));
    Ok(files)
}

fn text(image: &Image) -> Option<&str> {
    match image {
        Image::Missing => Some(""),
        Image::Content(bytes) if !bytes.contains(&0) => std::str::from_utf8(bytes).ok(),
        _ => None,
    }
}

fn unified_patch(path: &str, status: &str, changes: &Changes) -> String {
    let old = if status == "added" {
        "/dev/null".into()
    } else {
        format!("a/{path}")
    };
    let new = if status == "deleted" {
        "/dev/null".into()
    } else {
        format!("b/{path}")
    };
    let mut patch = format!("--- {old}\n+++ {new}\n");
    for hunk in &changes.hunks {
        let old_start = if hunk.old_lines == 0 {
            0
        } else {
            hunk.old_start
        };
        let new_start = if hunk.new_lines == 0 {
            0
        } else {
            hunk.new_start
        };
        let _ = writeln!(
            patch,
            "@@ -{old_start},{} +{new_start},{} @@",
            hunk.old_lines, hunk.new_lines
        );
        for line in &hunk.lines {
            patch.push_str(line);
            if !line.ends_with('\n') {
                patch.push_str("\n\\ No newline at end of file\n");
            }
        }
    }
    patch
}

#[cfg(test)]
#[path = "../../../tests/unit/codeagent/file_backup/message_diff.rs"]
mod tests;
