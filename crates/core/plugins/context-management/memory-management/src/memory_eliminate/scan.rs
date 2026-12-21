//! Memory directory scanning and file counting for elimination.

use std::{
    fs,
    path::{Component, Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

use context_management_contracts::memory::MemoryError;

/// One memory topic file discovered on disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemoryFileInfo {
    /// Relative filename using `/` separators.
    pub relative: String,
    /// Absolute path on disk.
    pub path: PathBuf,
    /// Modification time in Unix milliseconds.
    pub mtime_ms: i64,
}

pub(crate) fn mtime_ms(time: SystemTime) -> i64 {
    time.duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|duration| i64::try_from(duration.as_millis()).ok())
        .unwrap_or(0_i64)
}

fn relative_filename(root: &Path, path: &Path) -> String {
    let relative = path.strip_prefix(root).unwrap_or(path);
    relative
        .components()
        .filter_map(|component| match component {
            Component::Normal(part) => Some(part.to_string_lossy().into_owned()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("/")
}

/// Whether a relative memory path counts for elimination.
pub fn is_memory_file_relative(relative: &str) -> bool {
    let parts: Vec<&str> = relative.split('/').collect();
    let Some(name) = parts.last() else {
        return false;
    };
    if parts
        .iter()
        .any(|part| part.starts_with('.') || part.contains(".archive"))
    {
        return false;
    }
    !name.eq_ignore_ascii_case("MEMORY.md") && name.to_ascii_lowercase().ends_with(".md")
}

fn read_dir_entries(root: &Path) -> Result<Vec<MemoryFileInfo>, MemoryError> {
    if !root.is_dir() {
        return Err(MemoryError::DirUnavailable);
    }
    let mut files = Vec::new();
    let mut pending = vec![root.to_path_buf()];
    while let Some(directory) = pending.pop() {
        let entries = match fs::read_dir(&directory) {
            Ok(entries) => entries,
            Err(_) if directory == root => return Err(MemoryError::DirUnavailable),
            Err(_) => continue,
        };
        for entry in entries.flatten() {
            let Ok(file_type) = entry.file_type() else {
                continue;
            };
            let path = entry.path();
            if file_type.is_dir() {
                let name = entry.file_name().to_string_lossy().into_owned();
                if !name.starts_with('.') && !name.contains(".archive") {
                    pending.push(path);
                }
                continue;
            }
            if !file_type.is_file() {
                continue;
            }
            let relative = relative_filename(root, &path);
            if !is_memory_file_relative(&relative) {
                continue;
            }
            let mtime_ms = entry
                .metadata()
                .ok()
                .and_then(|metadata| metadata.modified().ok())
                .map(mtime_ms)
                .unwrap_or(0_i64);
            files.push(MemoryFileInfo {
                relative,
                path,
                mtime_ms,
            });
        }
    }
    files.sort_by(|left, right| left.relative.cmp(&right.relative));
    Ok(files)
}

/// Scan all evictable memory files without truncation.
pub fn scan_memory_files(memory_dir: &str) -> Result<Vec<MemoryFileInfo>, MemoryError> {
    read_dir_entries(Path::new(memory_dir))
}

/// Count evictable memory files in a single pass.
pub fn count_memory_files(memory_dir: &str) -> Result<u32, MemoryError> {
    let files = read_dir_entries(Path::new(memory_dir))?;
    Ok(u32::try_from(files.len()).unwrap_or(u32::MAX))
}
