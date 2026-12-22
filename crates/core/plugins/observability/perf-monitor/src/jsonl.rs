//! JSONL 持久化：逐事件追加单行 JSON，超过阈值轮转，目录按三重规则周期清理。
//! 行为基线见 old_perf.md §8：轮转 `<pid>_1.jsonl`；清理 7 天 / 200 文件 / 1 小时未修改，
//! 12 小时周期，只清理 `*.jsonl`，保护当前活跃文件。

use crate::events::PerfEvent;
use std::{
    fs, io,
    path::{Path, PathBuf},
    sync::Mutex,
    time::{Duration, SystemTime},
};
use tokio::sync::watch;

#[cfg(test)]
#[path = "../tests/unit/jsonl/tests.rs"]
mod tests;

/// 单一文件超过该时长未修改即清理。
const IDLE_LIMIT: Duration = Duration::from_secs(3600);
/// 目录内保留的文件上限。
const FILE_LIMIT: usize = 200;
/// 清理任务周期。
const CLEANUP_PERIOD: Duration = Duration::from_secs(12 * 3600);

/// 清理判定用的一条目录项。
#[derive(Clone, Debug)]
pub(crate) struct FileEntry {
    /// 文件路径。
    pub path: PathBuf,
    /// 最后修改时间。
    pub modified: SystemTime,
}

/// JSONL 写入器：追加事件、按阈值轮转、查询大小。
pub(crate) struct JsonlWriter {
    path: PathBuf,
    rotated: PathBuf,
    max_file_bytes: u64,
    state: Mutex<WriterState>,
}

#[derive(Default)]
struct WriterState {
    size: u64,
}

impl JsonlWriter {
    /// 以主文件路径与轮转阈值构造写入器。
    /// 轮转路径是主文件名加 `_1`（`<pid>.jsonl` → `<pid>_1.jsonl`）。
    pub(crate) fn new(path: PathBuf, max_file_bytes: u64) -> Self {
        let rotated = {
            let file_name = path
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default();
            let replacement = match file_name.rsplit_once('.') {
                Some((stem, extension)) => format!("{stem}_1.{extension}"),
                None => format!("{file_name}_1"),
            };
            path.with_file_name(replacement)
        };
        // 默认路径的父目录（<data_dir>/perf）由写入器负责创建；创建失败留给追加时
        // 的写失败隔离路径处理，不影响环形缓冲。
        if let Some(parent) = path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        Self {
            path,
            rotated,
            max_file_bytes,
            state: Mutex::new(WriterState::default()),
        }
    }

    /// 追加一条事件：单行 JSON 加换行。写入后超过阈值则把主文件轮转为 `_1` 副本并重新开始。
    pub(crate) fn append(&self, event: &PerfEvent) -> io::Result<()> {
        let line = serde_json::to_string(event).map_err(io::Error::other)?;
        let mut guard = self.state.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut file = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)?;
        file.write_all(line.as_bytes())?;
        file.write_all(b"\n")?;
        guard.size += line.len() as u64 + 1;
        if guard.size >= self.max_file_bytes {
            let _ = file.sync_all();
            drop(file);
            // Windows 上 `rename` 不覆盖既有目标，先移除旧副本。
            let _ = fs::remove_file(&self.rotated);
            fs::rename(&self.path, &self.rotated)?;
            guard.size = 0;
        }
        Ok(())
    }

    /// 主文件当前大小；文件不存在或不可读时为 0（对齐旧 statSync 失败语义）。
    pub(crate) fn size_bytes(&self) -> u64 {
        fs::metadata(&self.path).map(|metadata| metadata.len()).unwrap_or(0)
    }

    /// 启动周期清理任务：先执行一次，再每 12 小时执行；停止信号置位或发送端丢弃时结束。
    pub(crate) fn start_cleanup(
        &self,
        stop: watch::Receiver<bool>,
    ) -> tokio::task::JoinHandle<()> {
        let directory = self
            .path
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_default();
        let active = self.path.clone();
        tokio::spawn(async move {
            let mut stop = stop;
            loop {
                let _ = run_cleanup_once(&directory, &active);
                tokio::select! {
                    _ = tokio::time::sleep(CLEANUP_PERIOD) => {}
                    changed = stop.changed() => {
                        if changed.is_err() || *stop.borrow() {
                            break;
                        }
                    }
                }
            }
        })
    }
}

use std::io::Write;

/// 计算清理计划：排除活跃文件与非 `*.jsonl` 文件后，删除未修改超 1 小时（或超 7 天）的文件，
/// 并把文件数压到 200 以内（从最旧开始删）。
pub(crate) fn cleanup_plan(now: SystemTime, entries: Vec<FileEntry>, active: &Path) -> Vec<PathBuf> {
    let mut candidates: Vec<FileEntry> = entries
        .into_iter()
        .filter(|entry| {
            entry.path != active
                && entry
                    .path
                    .extension()
                    .is_some_and(|extension| extension == "jsonl")
        })
        .collect();
    let mut deletions: Vec<PathBuf> = candidates
        .iter()
        .filter(|entry| {
            now.duration_since(entry.modified)
                .is_ok_and(|age| age >= IDLE_LIMIT)
        })
        .map(|entry| entry.path.clone())
        .collect();
    let remaining: Vec<&FileEntry> = candidates
        .iter()
        .filter(|entry| {
            now.duration_since(entry.modified)
                .is_ok_and(|age| age < IDLE_LIMIT)
        })
        .collect();
    if remaining.len() > FILE_LIMIT {
        let mut survivors: Vec<&FileEntry> = remaining;
        survivors.sort_by_key(|entry| entry.modified);
        let excess = survivors.len() - FILE_LIMIT;
        deletions.extend(
            survivors
                .into_iter()
                .take(excess)
                .map(|entry| entry.path.clone()),
        );
    }
    candidates.clear();
    deletions
}

/// 执行一次目录清理，返回删除的文件数；单项删除失败不影响其余。
pub(crate) fn run_cleanup_once(directory: &Path, active: &Path) -> io::Result<usize> {
    let entries = collect_entries(directory)?;
    let plan = cleanup_plan(SystemTime::now(), entries, active);
    let mut removed = 0;
    for path in plan {
        if fs::remove_file(&path).is_ok() {
            removed += 1;
        }
    }
    Ok(removed)
}

fn collect_entries(directory: &Path) -> io::Result<Vec<FileEntry>> {
    let mut entries = Vec::new();
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        let modified = entry
            .metadata()
            .and_then(|metadata| metadata.modified())
            .unwrap_or(SystemTime::UNIX_EPOCH);
        entries.push(FileEntry {
            path: entry.path(),
            modified,
        });
    }
    Ok(entries)
}
