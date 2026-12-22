//! Buffered `_recallStats.json` store and synchronous file operations.

use std::{
    collections::{HashMap, HashSet},
    fs::{self, File, OpenOptions},
    io::{self, Write},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard, OnceLock},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use context_management_contracts::memory::{
    DegradeReason, MemoryError, MemoryStatEntry, MemoryStats, MemoryStatsApi, RecallShape,
};
use tracing::{debug, warn};

use crate::memory_stats::MemoryStatsConfig;

const STATS_FILE: &str = "_recallStats.json";
const LOCK_FILE: &str = "_recallStats.json.lock";
const LOCK_RETRIES: u32 = 3;
const LOCK_RETRY_DELAY: Duration = Duration::from_millis(10);

#[derive(Default)]
pub(crate) struct Buffers {
    entries: HashMap<PathBuf, HashMap<String, MemoryStatEntry>>,
    flushing: HashSet<PathBuf>,
    pending: HashSet<PathBuf>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|duration| u64::try_from(duration.as_millis()).ok())
        .unwrap_or(0_u64)
}

fn stats_path(memory_dir: &Path) -> PathBuf {
    memory_dir.join(STATS_FILE)
}

fn valid_stat_filename(filename: &str) -> bool {
    if filename.is_empty() {
        return false;
    }
    let name = Path::new(filename)
        .file_name()
        .and_then(|value| value.to_str())
        .unwrap_or(filename);
    let extension = Path::new(filename)
        .extension()
        .and_then(|value| value.to_str())
        .unwrap_or_default();
    !name.eq_ignore_ascii_case("MEMORY.md") && extension.eq_ignore_ascii_case("md")
}

fn merge_entry(target: &mut MemoryStatEntry, delta: &MemoryStatEntry) {
    target.recall_count = target.recall_count.saturating_add(delta.recall_count);
    target.last_accessed_at_ms = target.last_accessed_at_ms.max(delta.last_accessed_at_ms);
    target.low_quality_recall_count = target
        .low_quality_recall_count
        .saturating_add(delta.low_quality_recall_count);
    target.last_negative_feedback_at_ms = target
        .last_negative_feedback_at_ms
        .max(delta.last_negative_feedback_at_ms);
    target.last_positive_feedback_at_ms = target
        .last_positive_feedback_at_ms
        .max(delta.last_positive_feedback_at_ms);
    target.low_quality_hit_count = target
        .low_quality_hit_count
        .saturating_add(delta.low_quality_hit_count);
}

fn parse_stats(bytes: &[u8]) -> Result<MemoryStats, MemoryError> {
    serde_json::from_slice::<MemoryStats>(bytes).map_err(|_| MemoryError::StatsUnavailable)
}

fn read_stats_file(memory_dir: &Path) -> Result<MemoryStats, MemoryError> {
    let path = stats_path(memory_dir);
    match fs::read(&path) {
        Ok(bytes) => parse_stats(&bytes),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Err(MemoryError::StatsUnavailable),
        Err(error) => Err(error.into()),
    }
}

fn read_stats_for_update(memory_dir: &Path) -> Result<MemoryStats, MemoryError> {
    let path = stats_path(memory_dir);
    match fs::read(&path) {
        Ok(bytes) => parse_stats(&bytes),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(MemoryStats::new()),
        Err(error) => Err(error.into()),
    }
}

fn read_stats_for_flush(memory_dir: &Path) -> Result<MemoryStats, MemoryError> {
    let path = stats_path(memory_dir);
    match fs::read(&path) {
        Ok(bytes) => Ok(parse_stats(&bytes).unwrap_or_default()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(MemoryStats::new()),
        Err(error) => Err(error.into()),
    }
}

fn ensure_wx_file(path: &Path) -> Result<(), MemoryError> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    match OpenOptions::new().write(true).create_new(true).open(path) {
        Ok(mut file) => {
            file.write_all(b"{}")?;
            Ok(())
        }
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => Ok(()),
        Err(error) => Err(error.into()),
    }
}

fn write_stats_file(memory_dir: &Path, stats: &MemoryStats) -> Result<(), MemoryError> {
    let path = stats_path(memory_dir);
    ensure_wx_file(&path)?;
    let bytes = serde_json::to_vec_pretty(stats)
        .map_err(|error| MemoryError::Internal(error.to_string()))?;
    fs::write(path, bytes)?;
    Ok(())
}

struct LockFile {
    path: PathBuf,
    _file: File,
}

impl Drop for LockFile {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

fn acquire_file_lock(memory_dir: &Path) -> Result<LockFile, MemoryError> {
    let lock_path = memory_dir.join(LOCK_FILE);
    if let Some(parent) = lock_path.parent() {
        fs::create_dir_all(parent)?;
    }
    for attempt in 0..LOCK_RETRIES {
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&lock_path)
        {
            Ok(file) => {
                return Ok(LockFile {
                    path: lock_path,
                    _file: file,
                });
            }
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                if attempt + 1 < LOCK_RETRIES {
                    std::thread::sleep(LOCK_RETRY_DELAY);
                }
            }
            Err(error) => return Err(error.into()),
        }
    }
    Err(MemoryError::LockFailed(
        "recall stats lock retries exhausted".into(),
    ))
}

fn with_file_lock<T>(
    memory_dir: &Path,
    operation: impl FnOnce() -> Result<T, MemoryError>,
) -> Result<T, MemoryError> {
    fn process_lock(memory_dir: &Path) -> Arc<Mutex<()>> {
        static LOCKS: OnceLock<Mutex<HashMap<PathBuf, Arc<Mutex<()>>>>> = OnceLock::new();
        let locks = LOCKS.get_or_init(|| Mutex::new(HashMap::new()));
        let mut guard = lock(locks);
        guard
            .entry(memory_dir.to_path_buf())
            .or_insert_with(|| Arc::new(Mutex::new(())))
            .clone()
    }
    let process_lock = process_lock(memory_dir);
    let _process_guard = lock(&process_lock);
    let _lock = acquire_file_lock(memory_dir)?;
    operation()
}

/// Read per-file recall statistics. Missing or corrupt files return `StatsUnavailable`.
pub fn read_memory_stats(memory_dir: &str) -> Result<MemoryStats, MemoryError> {
    read_stats_file(Path::new(memory_dir))
}

/// Write a full statistics map directly to `_recallStats.json` under the file lock.
pub fn write_memory_stats(memory_dir: &str, stats: &MemoryStats) -> Result<(), MemoryError> {
    let dir = Path::new(memory_dir);
    with_file_lock(dir, || write_stats_file(dir, stats))
}

/// Apply negative feedback degradation and persist immediately.
pub fn degrade_memory_stat(
    memory_dir: &str,
    filename: &str,
    reason: DegradeReason,
) -> Result<(), MemoryError> {
    let dir = Path::new(memory_dir);
    let now = now_ms();
    with_file_lock(dir, || {
        let mut stats = read_stats_for_update(dir)?;
        let entry = stats.entry(filename.to_owned()).or_default();
        match reason {
            DegradeReason::NegativeFeedback => {
                entry.recall_count = entry.recall_count.saturating_sub(1).max(0);
                entry.low_quality_recall_count = entry.low_quality_recall_count.saturating_add(1);
                entry.last_negative_feedback_at_ms = now;
            }
        }
        write_stats_file(dir, &stats)
    })
}

/// Remove one file's statistics.
pub fn remove_memory_stat(memory_dir: &str, filename: &str) -> Result<(), MemoryError> {
    let dir = Path::new(memory_dir);
    if !stats_path(dir).is_file() {
        return Ok(());
    }
    with_file_lock(dir, || {
        let mut stats = read_stats_for_update(dir)?;
        if stats.remove(filename).is_some() {
            write_stats_file(dir, &stats)?;
        }
        Ok(())
    })
}

/// Remove statistics for files not in `existing_filenames`. No write when unchanged.
pub fn cleanup_orphaned_stats(
    memory_dir: &str,
    existing_filenames: &HashSet<String>,
) -> Result<usize, MemoryError> {
    let dir = Path::new(memory_dir);
    if !stats_path(dir).is_file() {
        return Ok(0);
    }
    with_file_lock(dir, || {
        let mut stats = read_stats_for_update(dir)?;
        let before = stats.len();
        stats.retain(|filename, _| existing_filenames.contains(filename));
        let removed = before.saturating_sub(stats.len());
        if removed > 0 {
            write_stats_file(dir, &stats)?;
        }
        Ok(removed)
    })
}

fn archive_target_key(key: &str) -> Option<String> {
    let normalized = key.replace('\\', "/");
    let parts: Vec<&str> = normalized.split('/').collect();
    if parts.contains(&".archived")
        && let Some(target) = parts.last()
        && *target != ".archived"
        && !target.is_empty()
    {
        return Some((*target).to_owned());
    }
    normalized
        .strip_suffix(".archived")
        .filter(|stem| !stem.is_empty())
        .map(str::to_owned)
}

/// Merge archived entries (`.archived/...`) into their main entries.
pub fn merge_archived_stats(memory_dir: &str) -> Result<usize, MemoryError> {
    let dir = Path::new(memory_dir);
    if !stats_path(dir).is_file() {
        return Ok(0);
    }
    with_file_lock(dir, || {
        let mut stats = read_stats_for_update(dir)?;
        let archived: Vec<(String, String)> = stats
            .keys()
            .filter_map(|key| archive_target_key(key).map(|target| (key.clone(), target)))
            .filter(|(source, target)| source != target)
            .collect();
        let merged = archived.len();
        for (source, target) in archived {
            if let Some(source_entry) = stats.remove(&source) {
                merge_entry(stats.entry(target).or_default(), &source_entry);
            }
        }
        if merged > 0 {
            write_stats_file(dir, &stats)?;
        }
        Ok(merged)
    })
}

/// Compute recall-shape telemetry from a statistics map.
pub fn compute_recall_shape(stats: &MemoryStats) -> RecallShape {
    let total_files = u32::try_from(stats.len()).unwrap_or(u32::MAX);
    let mut total_recalls = 0_i64;
    let mut files_with_recalls = 0_u32;
    for entry in stats.values() {
        let count = i64::from(entry.recall_count.max(0));
        total_recalls = total_recalls.saturating_add(count);
        if count > 0_i64 {
            files_with_recalls = files_with_recalls.saturating_add(1);
        }
    }
    RecallShape {
        total_files,
        total_recalls,
        files_with_recalls,
        files_never_recalled: total_files.saturating_sub(files_with_recalls),
    }
}

/// Read statistics from a directory, compute the recall shape and log it.
pub fn log_memory_recall_shape(memory_dir: &str) -> RecallShape {
    let stats = read_stats_file(Path::new(memory_dir)).unwrap_or_default();
    let shape = compute_recall_shape(&stats);
    agent_telemetry::event!(Debug, "memory_recall_shape");
    debug!(
        total_files = shape.total_files,
        total_recalls = shape.total_recalls,
        files_with_recalls = shape.files_with_recalls,
        files_never_recalled = shape.files_never_recalled,
        "memory_recall_shape"
    );
    shape
}

fn active_markdown_filenames(memory_dir: &Path) -> HashSet<String> {
    let mut names = HashSet::new();
    let mut pending = vec![memory_dir.to_path_buf()];
    while let Some(directory) = pending.pop() {
        let Ok(entries) = fs::read_dir(&directory) else {
            continue;
        };
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with('.') {
                continue;
            }
            let path = entry.path();
            let Ok(file_type) = entry.file_type() else {
                continue;
            };
            if file_type.is_dir() {
                pending.push(path);
                continue;
            }
            if !file_type.is_file() {
                continue;
            }
            let extension = path
                .extension()
                .and_then(|value| value.to_str())
                .unwrap_or_default();
            if !extension.eq_ignore_ascii_case("md") || name.eq_ignore_ascii_case("MEMORY.md") {
                continue;
            }
            if let Ok(relative) = path.strip_prefix(memory_dir) {
                let key = relative
                    .components()
                    .filter_map(|component| match component {
                        std::path::Component::Normal(part) => {
                            Some(part.to_string_lossy().into_owned())
                        }
                        _ => None,
                    })
                    .collect::<Vec<_>>()
                    .join("/");
                names.insert(key);
            }
        }
    }
    names
}

/// Shared buffered statistics store.
#[derive(Clone)]
pub struct MemoryStatsStore {
    buffers: Arc<Mutex<Buffers>>,
    dir_locks: Arc<Mutex<HashMap<PathBuf, Arc<Mutex<()>>>>>,
}

impl MemoryStatsStore {
    /// Create a new store. Flush scheduling is owned by the plugin.
    pub fn new(_config: MemoryStatsConfig) -> Self {
        Self {
            buffers: Arc::new(Mutex::new(Buffers::default())),
            dir_locks: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    fn dir_lock(&self, dir: &Path) -> Arc<Mutex<()>> {
        let mut locks = lock(&self.dir_locks);
        locks
            .entry(dir.to_path_buf())
            .or_insert_with(|| Arc::new(Mutex::new(())))
            .clone()
    }

    /// Buffer one recall event for a Markdown memory file.
    pub fn record_recall(&self, memory_dir: &str, filename: &str, source: &str) {
        if !valid_stat_filename(filename) {
            return;
        }
        let dir = PathBuf::from(memory_dir);
        let now = now_ms();
        let mut buffers = lock(&self.buffers);
        let directory = buffers.entries.entry(dir.clone()).or_default();
        let entry = directory.entry(filename.to_owned()).or_default();
        entry.recall_count = entry.recall_count.saturating_add(1);
        entry.last_accessed_at_ms = now;
        if buffers.flushing.contains(&dir) {
            buffers.pending.insert(dir);
        }
        drop(buffers);
        agent_telemetry::event!(Debug, "memory_recall_buffered");
        debug!(source = %source, "memory_recall_buffered");
    }

    fn write_buffered(
        &self,
        dir: &Path,
        buffered: &HashMap<String, MemoryStatEntry>,
    ) -> Result<(), MemoryError> {
        let dir_lock = self.dir_lock(dir);
        let _guard = lock(&dir_lock);
        with_file_lock(dir, || {
            ensure_wx_file(&stats_path(dir))?;
            let mut stats = read_stats_for_flush(dir)?;
            for (filename, delta) in buffered {
                merge_entry(stats.entry(filename.clone()).or_default(), delta);
            }
            write_stats_file(dir, &stats)
        })
    }

    fn flush_dir(&self, dir: &Path) -> Result<(), MemoryError> {
        loop {
            let buffered = {
                let mut buffers = lock(&self.buffers);
                if buffers.flushing.contains(dir) {
                    buffers.pending.insert(dir.to_path_buf());
                    return Ok(());
                }
                let Some(buffered) = buffers.entries.remove(dir) else {
                    buffers.pending.remove(dir);
                    return Ok(());
                };
                buffers.pending.remove(dir);
                buffers.flushing.insert(dir.to_path_buf());
                buffered
            };
            let result = self.write_buffered(dir, &buffered);
            let mut buffers = lock(&self.buffers);
            buffers.flushing.remove(dir);
            if result.is_err() {
                let directory = buffers.entries.entry(dir.to_path_buf()).or_default();
                for (filename, delta) in buffered {
                    merge_entry(directory.entry(filename).or_default(), &delta);
                }
                return result;
            }
            if !buffers.pending.remove(dir) && !buffers.entries.contains_key(dir) {
                return Ok(());
            }
        }
    }

    /// Flush every buffered memory directory.
    pub fn flush_all_buffers(&self) -> Result<(), MemoryError> {
        let directories: Vec<PathBuf> = lock(&self.buffers).entries.keys().cloned().collect();
        let mut first_error = None;
        for dir in directories {
            if let Err(error) = self.flush_dir(&dir)
                && first_error.is_none()
            {
                first_error = Some(error);
            }
        }
        if let Some(error) = first_error {
            agent_telemetry::event!(Warn, "memory_stats_flush_failed");
            warn!(error = %error.kind(), "memory_stats_flush_failed");
            return Err(error);
        }
        Ok(())
    }

    /// Remove a file's statistics from the buffer and disk.
    pub fn remove_memory_stat(&self, memory_dir: &str, filename: &str) -> Result<(), MemoryError> {
        let dir = PathBuf::from(memory_dir);
        {
            let mut buffers = lock(&self.buffers);
            if let Some(directory) = buffers.entries.get_mut(&dir) {
                directory.remove(filename);
                if directory.is_empty() {
                    buffers.entries.remove(&dir);
                }
            }
        }
        remove_memory_stat(memory_dir, filename)
    }

    /// Remove orphan statistics from buffer and disk.
    pub fn cleanup_orphaned_stats(
        &self,
        memory_dir: &str,
        existing_filenames: &HashSet<String>,
    ) -> Result<usize, MemoryError> {
        let dir = PathBuf::from(memory_dir);
        {
            let mut buffers = lock(&self.buffers);
            if let Some(directory) = buffers.entries.get_mut(&dir) {
                directory.retain(|filename, _| existing_filenames.contains(filename));
                if directory.is_empty() {
                    buffers.entries.remove(&dir);
                }
            }
        }
        cleanup_orphaned_stats(memory_dir, existing_filenames)
    }

    /// Merge archived statistics from disk.
    pub fn merge_archived_stats(&self, memory_dir: &str) -> Result<usize, MemoryError> {
        merge_archived_stats(memory_dir)
    }

    /// Handle a `memory-management/memory.write` event: merge archives, then clean orphan entries.
    pub fn sync_after_write(&self, memory_dir: &str) {
        if let Err(error) = self.merge_archived_stats(memory_dir) {
            agent_telemetry::event!(Warn, "memory_stats_archive_merge_failed");
            warn!(error = %error.kind(), "memory_stats_archive_merge_failed");
        }
        let existing = active_markdown_filenames(Path::new(memory_dir));
        if let Err(error) = self.cleanup_orphaned_stats(memory_dir, &existing) {
            agent_telemetry::event!(Warn, "memory_stats_orphan_cleanup_failed");
            warn!(error = %error.kind(), "memory_stats_orphan_cleanup_failed");
        }
    }

    /// Read recall-shape telemetry for a directory.
    pub fn log_memory_recall_shape(&self, memory_dir: &str) -> RecallShape {
        log_memory_recall_shape(memory_dir)
    }
}

impl MemoryStatsApi for MemoryStatsStore {
    fn degrade_memory_stat(
        &self,
        memory_dir: &str,
        filename: &str,
        reason: DegradeReason,
    ) -> Result<(), MemoryError> {
        degrade_memory_stat(memory_dir, filename, reason)
    }

    fn read_memory_stats(&self, memory_dir: &str) -> Result<MemoryStats, MemoryError> {
        read_memory_stats(memory_dir)
    }

    fn remove_memory_stat(&self, memory_dir: &str, filename: &str) -> Result<(), MemoryError> {
        MemoryStatsStore::remove_memory_stat(self, memory_dir, filename)
    }

    fn cleanup_orphaned_stats(
        &self,
        memory_dir: &str,
        existing_filenames: &HashSet<String>,
    ) -> Result<usize, MemoryError> {
        MemoryStatsStore::cleanup_orphaned_stats(self, memory_dir, existing_filenames)
    }

    fn merge_archived_stats(&self, memory_dir: &str) -> Result<usize, MemoryError> {
        MemoryStatsStore::merge_archived_stats(self, memory_dir)
    }

    fn flush_all_buffers(&self) -> Result<(), MemoryError> {
        MemoryStatsStore::flush_all_buffers(self)
    }

    fn log_memory_recall_shape(&self, memory_dir: &str) -> RecallShape {
        MemoryStatsStore::log_memory_recall_shape(self, memory_dir)
    }
}
