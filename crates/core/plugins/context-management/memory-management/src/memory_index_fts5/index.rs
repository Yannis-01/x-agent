//! FTS5 index implementation: incremental sync, reconcile, rebuild and query.

use std::{
    collections::{HashMap, HashSet},
    fs,
    path::{Path, PathBuf},
    sync::{Mutex, OnceLock},
    time::{Duration, Instant},
};

use context_management_contracts::memory::{
    FindRelevantMemoriesOptions, Fts5Match, MemoryError, MemoryFrontmatterType, MemoryIndex,
    RelevantMemory,
};

use crate::memory_index_fts5::{
    query::{file_mtime_ms, run_query},
    scan::{
        Frontmatter, IndexFile, body_after_frontmatter, dir_stamp, load_index_entries,
        parse_frontmatter, read_index_file, scan_markdown_files,
    },
    schema::{
        SchemaStatus, connection_for, db_path, delete_mtime, delete_rows_by_filename, drop_schema,
        initialize_schema, insert_entry, load_mtimes, lock, remove_database_files, schema_status,
    },
};

const DEFAULT_SCAN_TIMEOUT_MS: u32 = 2000;

/// Incremental reconcile result counters.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ReconcileStats {
    /// Newly indexed files.
    pub added: usize,
    /// Re-indexed changed files.
    pub updated: usize,
    /// Removed files.
    pub removed: usize,
    /// Unchanged files skipped via the mtime side table.
    pub skipped: usize,
}

fn rebuilding() -> &'static Mutex<HashSet<PathBuf>> {
    static REBUILDING: OnceLock<Mutex<HashSet<PathBuf>>> = OnceLock::new();
    REBUILDING.get_or_init(|| Mutex::new(HashSet::new()))
}

struct RebuildGuard {
    path: PathBuf,
}

impl Drop for RebuildGuard {
    fn drop(&mut self) {
        lock(rebuilding()).remove(&self.path);
    }
}

fn begin_rebuild(path: &Path) -> Option<RebuildGuard> {
    let mut set = lock(rebuilding());
    if !set.insert(path.to_path_buf()) {
        return None;
    }
    Some(RebuildGuard {
        path: path.to_path_buf(),
    })
}

fn is_rebuilding(path: &Path) -> bool {
    lock(rebuilding()).contains(path)
}

fn resolve_memory_dir(memory_dir: &str) -> Result<PathBuf, MemoryError> {
    if memory_dir.trim().is_empty() {
        return Err(MemoryError::DirUnavailable);
    }
    let path = Path::new(memory_dir);
    if !path.is_dir() {
        return Err(MemoryError::DirUnavailable);
    }
    let canonical = fs::canonicalize(path).map_err(|_| MemoryError::DirUnavailable)?;
    Ok(strip_verbatim_prefix(canonical))
}

fn strip_verbatim_prefix(path: PathBuf) -> PathBuf {
    #[cfg(windows)]
    {
        let text = path.to_string_lossy();
        if let Some(rest) = text.strip_prefix(r"\\?\UNC\") {
            return PathBuf::from(format!(r"\\{rest}"));
        }
        if let Some(rest) = text.strip_prefix(r"\\?\") {
            return PathBuf::from(rest.to_string());
        }
    }
    path
}

fn relative_filename(memory_dir: &Path, filepath: &Path) -> String {
    let relative = filepath
        .strip_prefix(memory_dir)
        .ok()
        .or_else(|| {
            filepath
                .strip_prefix(fs::canonicalize(memory_dir).ok()?.as_path())
                .ok()
        })
        .unwrap_or(filepath);
    relative
        .components()
        .filter_map(|component| match component {
            std::path::Component::Normal(part) => Some(part.to_string_lossy().into_owned()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("/")
}

fn build_entry(
    filename: &str,
    filepath: &Path,
    mtime_ms: i64,
    frontmatter: Frontmatter,
    body: &str,
) -> IndexFile {
    let kind = frontmatter
        .kind
        .map(|kind| kind.as_str().to_owned())
        .unwrap_or_else(|| "unknown".into());
    IndexFile {
        filename: filename.to_owned(),
        filepath: filepath.to_path_buf(),
        mtime_ms,
        original_description: frontmatter.description.clone(),
        description_tokens: crate::memory_index_fts5::tokenize::tokenize_for_indexing(
            &frontmatter.description,
        )
        .join(" "),
        content_tokens: crate::memory_index_fts5::tokenize::tokenize_for_indexing(body).join(" "),
        kind,
        layer: frontmatter.layer.map(|layer| layer.as_str().to_owned()),
    }
}

/// Process-wide FTS5 memory index provider.
#[derive(Default)]
pub struct Fts5Index {
    scan_timeout_ms: u32,
    dir_mtimes: Mutex<HashMap<PathBuf, u128>>,
}

impl Fts5Index {
    /// Create an index with the default 2000 ms scan budget.
    pub fn new() -> Self {
        Self {
            scan_timeout_ms: DEFAULT_SCAN_TIMEOUT_MS,
            dir_mtimes: Mutex::new(HashMap::new()),
        }
    }

    /// Create an index with an overridable scan budget (tests and diagnostics).
    pub fn with_scan_timeout_ms(scan_timeout_ms: u32) -> Self {
        Self {
            scan_timeout_ms,
            dir_mtimes: Mutex::new(HashMap::new()),
        }
    }

    fn deadline(&self) -> Instant {
        Instant::now() + Duration::from_millis(u64::from(self.scan_timeout_ms))
    }

    fn invalidate_dir(&self, dir: &Path) {
        lock(&self.dir_mtimes).remove(dir);
    }

    /// Index one memory file. Experience files are skipped.
    pub fn insert_memory(
        &self,
        memory_dir: &str,
        filename: &str,
        memory_type: Option<&str>,
    ) -> Result<bool, MemoryError> {
        if memory_type.is_some_and(|value| value.eq_ignore_ascii_case("experience")) {
            return Ok(false);
        }
        let dir = resolve_memory_dir(memory_dir)?;
        let raw_path = Path::new(filename);
        let filepath = if raw_path.is_absolute() {
            raw_path.to_path_buf()
        } else {
            dir.join(raw_path)
        };
        let file_name = filepath
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or_default();
        let extension = filepath
            .extension()
            .and_then(|value| value.to_str())
            .unwrap_or_default();
        let relative = relative_filename(&dir, &filepath);
        if file_name.eq_ignore_ascii_case("MEMORY.md")
            || !extension.eq_ignore_ascii_case("md")
            || relative
                .split('/')
                .any(|part| part.starts_with('.') || part.contains(".archive"))
        {
            return Ok(false);
        }
        let metadata = fs::metadata(&filepath)?;
        if !metadata.is_file() {
            return Err(MemoryError::Internal("memory path is not a file".into()));
        }
        let text = fs::read_to_string(&filepath)?;
        let frontmatter = parse_frontmatter(&text).map_err(MemoryError::Internal)?;
        if frontmatter.kind == Some(MemoryFrontmatterType::Experience) {
            return Ok(false);
        }
        let mtime = metadata
            .modified()
            .map(crate::memory_index_fts5::scan::mtime_ms)
            .unwrap_or(0_i64);
        let entry = build_entry(
            &relative,
            &filepath,
            mtime,
            frontmatter,
            body_after_frontmatter(&text),
        );
        let connection = connection_for(&db_path(&dir))?;
        let connection = lock(&connection);
        match schema_status(&connection)? {
            SchemaStatus::Ready => {}
            SchemaStatus::Missing | SchemaStatus::Old => {
                drop_schema(&connection)?;
                initialize_schema(&connection)?;
            }
        }
        delete_rows_by_filename(&connection, &entry.filename)?;
        insert_entry(&connection, &entry)?;
        drop(connection);
        self.invalidate_dir(&dir);
        Ok(true)
    }

    /// Delete one indexed memory file and its mtime side-table row.
    pub fn delete_memory(&self, memory_dir: &str, filename: &str) -> Result<(), MemoryError> {
        let dir = resolve_memory_dir(memory_dir)?;
        let database = db_path(&dir);
        if !database.is_file() {
            return Ok(());
        }
        let connection = connection_for(&database)?;
        let connection = lock(&connection);
        if schema_status(&connection)? == SchemaStatus::Ready {
            let relative = if Path::new(filename).is_absolute() {
                relative_filename(&dir, Path::new(filename))
            } else {
                filename.replace('\\', "/")
            };
            delete_rows_by_filename(&connection, &relative)?;
            delete_mtime(&connection, &relative)?;
            if relative != filename {
                delete_rows_by_filename(&connection, filename)?;
                delete_mtime(&connection, filename)?;
            }
        }
        drop(connection);
        self.invalidate_dir(&dir);
        Ok(())
    }

    /// Rebuild the index by dropping its tables and scanning the directory.
    pub fn rebuild_index(&self, memory_dir: &str) -> Result<usize, MemoryError> {
        let dir = resolve_memory_dir(memory_dir)?;
        let _guard = begin_rebuild(&dir).ok_or(MemoryError::IndexUnavailable)?;
        let entries = load_index_entries(&dir, self.deadline())?.ok_or(MemoryError::ScanTimeout)?;
        let database = db_path(&dir);
        let connection = connection_for(&database)?;
        let connection = lock(&connection);
        drop_schema(&connection)?;
        initialize_schema(&connection)?;
        for entry in &entries {
            insert_entry(&connection, entry)?;
        }
        drop(connection);
        lock(&self.dir_mtimes).insert(dir.clone(), dir_stamp(&dir)?);
        Ok(entries.len())
    }

    /// Delete the database file, invalidate caches and rebuild from scratch.
    pub fn force_rebuild_index(&self, memory_dir: &str) -> Result<usize, MemoryError> {
        let dir = resolve_memory_dir(memory_dir)?;
        let _guard = begin_rebuild(&dir).ok_or(MemoryError::IndexUnavailable)?;
        let database = db_path(&dir);
        remove_database_files(&database)?;
        self.invalidate_dir(&dir);
        let entries = load_index_entries(&dir, self.deadline())?.ok_or(MemoryError::ScanTimeout)?;
        let connection = connection_for(&database)?;
        let connection = lock(&connection);
        initialize_schema(&connection)?;
        for entry in &entries {
            insert_entry(&connection, entry)?;
        }
        drop(connection);
        lock(&self.dir_mtimes).insert(dir.clone(), dir_stamp(&dir)?);
        Ok(entries.len())
    }

    /// Incrementally reconcile changed, added and removed files.
    pub fn reconcile_index(&self, memory_dir: &str) -> Result<ReconcileStats, MemoryError> {
        let dir = resolve_memory_dir(memory_dir)?;
        let database = db_path(&dir);
        if !database.is_file() || is_rebuilding(&dir) {
            return Ok(ReconcileStats::default());
        }
        let current_stamp = dir_stamp(&dir)?;
        #[cfg(not(windows))]
        if lock(&self.dir_mtimes).get(&dir).copied() == Some(current_stamp) {
            return Ok(ReconcileStats::default());
        }
        let deadline = self.deadline();
        let (files, timed_out) = scan_markdown_files(&dir, deadline, true)?;
        if timed_out {
            return Err(MemoryError::ScanTimeout);
        }
        let connection = connection_for(&database)?;
        let connection = lock(&connection);
        if schema_status(&connection)? != SchemaStatus::Ready {
            return Err(MemoryError::IndexUnavailable);
        }
        let existing = load_mtimes(&connection)?;
        let mut stats = ReconcileStats::default();
        let mut actual_names: HashSet<String> = HashSet::new();
        for file in files {
            if Instant::now() >= deadline {
                return Err(MemoryError::ScanTimeout);
            }
            actual_names.insert(file.filename.clone());
            let prior = existing.get(&file.filename).copied();
            if prior.is_some_and(|mtime| (mtime - file.mtime_ms as f64).abs() < 1.0_f64) {
                stats.skipped += 1;
                continue;
            }
            let Some(entry) = read_index_file(&file) else {
                if prior.is_some() {
                    delete_rows_by_filename(&connection, &file.filename)?;
                    delete_mtime(&connection, &file.filename)?;
                    stats.removed += 1;
                }
                continue;
            };
            if prior.is_none() {
                stats.added += 1;
            } else {
                stats.updated += 1;
            }
            delete_rows_by_filename(&connection, &entry.filename)?;
            insert_entry(&connection, &entry)?;
        }
        for filename in existing.keys() {
            if !actual_names.contains(filename) {
                delete_rows_by_filename(&connection, filename)?;
                delete_mtime(&connection, filename)?;
                stats.removed += 1;
            }
        }
        drop(connection);
        lock(&self.dir_mtimes).insert(dir, current_stamp);
        Ok(stats)
    }

    /// Execute a filtered query and return FTS5 match metadata.
    pub fn query_matches(
        &self,
        query: &str,
        memory_dir: &str,
        opts: &FindRelevantMemoriesOptions,
    ) -> Result<Vec<Fts5Match>, MemoryError> {
        if opts.cancel_signal.as_ref().is_some_and(contracts_cancelled) {
            return Ok(Vec::new());
        }
        let dir = resolve_memory_dir(memory_dir)?;
        if is_rebuilding(&dir) {
            return Ok(Vec::new());
        }
        let database = db_path(&dir);
        if !database.is_file() {
            self.rebuild_index(memory_dir)?;
            return Ok(Vec::new());
        }
        let ready = match connection_for(&database) {
            Ok(connection) => {
                let connection = lock(&connection);
                matches!(schema_status(&connection), Ok(SchemaStatus::Ready))
            }
            Err(_) => false,
        };
        if !ready {
            if self.force_rebuild_index(memory_dir).is_err() {
                let _ = self.rebuild_index(memory_dir);
            }
            return Ok(Vec::new());
        }
        if self.reconcile_index(memory_dir).is_err() {
            return Ok(Vec::new());
        }
        let connection = connection_for(&database)?;
        let connection = lock(&connection);
        match run_query(
            &connection,
            query,
            &opts.already_surfaced,
            &opts.exclude_types,
        ) {
            Ok(matches) => Ok(matches),
            Err(_) => {
                drop(connection);
                let _ = self.force_rebuild_index(memory_dir);
                Ok(Vec::new())
            }
        }
    }
}

fn contracts_cancelled(token: &core_contracts::CancellationToken) -> bool {
    token.is_cancelled()
}

impl MemoryIndex for Fts5Index {
    fn find_relevant(
        &self,
        query: &str,
        memory_dir: &str,
        opts: &FindRelevantMemoriesOptions,
    ) -> Result<Vec<RelevantMemory>, MemoryError> {
        let matches = self.query_matches(query, memory_dir, opts)?;
        Ok(matches
            .into_iter()
            .map(|matched| RelevantMemory {
                mtime_ms: file_mtime_ms(&matched.filepath),
                path: matched.filepath,
                description: matched.description,
                score_ratio: matched.normalized_score,
            })
            .collect())
    }
}
