//! Experience index persistence, self-healing rebuild and legacy rebuild.

use std::{
    collections::{HashMap, HashSet},
    fs::{self, File, OpenOptions},
    io,
    path::{Path, PathBuf},
    thread,
    time::Duration,
};

use context_management_contracts::memory::{
    ExperienceIndex, ExperienceIndexEntry, LexicalIndex, LexicalIndexStats, MemoryError,
    MemoryStatsService,
};
use tracing::warn;

use crate::memory_experience::{
    constants::low_quality_penalty,
    frontmatter::{build_legacy_entry, build_v2_entry, now_ms, parse_experience_frontmatter},
    preprocess::tokenize_field,
};

/// Experience index filename.
pub const INDEX_FILE: &str = "_experienceIndex.json";
/// Lexical index filename.
pub const LEXICAL_INDEX_FILE: &str = "lexical-v1.json";
const LOCK_FILE: &str = "_experienceIndex.json.lock";
const LOCK_RETRIES: u32 = 3_u32;
const LOCK_RETRY_DELAY: Duration = Duration::from_millis(10);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum IndexStatus {
    Ok,
    Missing,
    Corrupted,
}

pub(crate) struct IndexRead {
    pub(crate) index: ExperienceIndex,
    pub(crate) status: IndexStatus,
    pub(crate) missing_low_quality: HashSet<String>,
}

pub(crate) struct LexicalRead {
    pub(crate) index: LexicalIndex,
    pub(crate) status: IndexStatus,
}

fn index_path(memory_dir: &Path) -> PathBuf {
    memory_dir.join(INDEX_FILE)
}

fn lexical_path(memory_dir: &Path) -> PathBuf {
    memory_dir.join(LEXICAL_INDEX_FILE)
}

fn mtime_ms(path: &Path) -> i64 {
    fs::metadata(path)
        .and_then(|metadata| metadata.modified())
        .ok()
        .and_then(|modified| {
            let millis = modified
                .duration_since(std::time::UNIX_EPOCH)
                .ok()?
                .as_millis();
            i64::try_from(millis).ok()
        })
        .unwrap_or(0_i64)
}

pub(crate) fn read_index_state(memory_dir: &Path) -> Result<IndexRead, MemoryError> {
    let path = index_path(memory_dir);
    let bytes = match fs::read(&path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Ok(IndexRead {
                index: ExperienceIndex::default(),
                status: IndexStatus::Missing,
                missing_low_quality: HashSet::new(),
            });
        }
        Err(error) => return Err(error.into()),
    };
    let value: serde_json::Value = match serde_json::from_slice(&bytes) {
        Ok(value) => value,
        Err(_) => {
            return Ok(IndexRead {
                index: ExperienceIndex {
                    corrupted: true,
                    ..ExperienceIndex::default()
                },
                status: IndexStatus::Corrupted,
                missing_low_quality: HashSet::new(),
            });
        }
    };
    let index: ExperienceIndex = match serde_json::from_value(value.clone()) {
        Ok(index) => index,
        Err(_) => {
            return Ok(IndexRead {
                index: ExperienceIndex {
                    corrupted: true,
                    ..ExperienceIndex::default()
                },
                status: IndexStatus::Corrupted,
                missing_low_quality: HashSet::new(),
            });
        }
    };
    let mut missing_low_quality = HashSet::new();
    if let Some(entries) = value.get("entries").and_then(serde_json::Value::as_array) {
        for entry in entries {
            let filename = entry
                .get("filename")
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned);
            let has_field = entry.get("lowQualityRecallCount").is_some()
                || entry.get("low_quality_recall_count").is_some();
            if !has_field && let Some(filename) = filename {
                missing_low_quality.insert(filename);
            }
        }
    }
    Ok(IndexRead {
        index,
        status: IndexStatus::Ok,
        missing_low_quality,
    })
}

pub(crate) fn read_lexical_state(memory_dir: &Path) -> Result<LexicalRead, MemoryError> {
    let path = lexical_path(memory_dir);
    let bytes = match fs::read(&path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Ok(LexicalRead {
                index: LexicalIndex::default(),
                status: IndexStatus::Missing,
            });
        }
        Err(error) => return Err(error.into()),
    };
    match serde_json::from_slice::<LexicalIndex>(&bytes) {
        Ok(index) => Ok(LexicalRead {
            index,
            status: IndexStatus::Ok,
        }),
        Err(_) => Ok(LexicalRead {
            index: LexicalIndex {
                corrupted: true,
                ..LexicalIndex::default()
            },
            status: IndexStatus::Corrupted,
        }),
    }
}

fn write_json<T: serde::Serialize>(path: &Path, value: &T) -> Result<(), MemoryError> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let bytes = serde_json::to_vec_pretty(value)
        .map_err(|error| MemoryError::Internal(error.to_string()))?;
    fs::write(path, bytes)?;
    Ok(())
}

pub(crate) fn write_index_file(
    memory_dir: &Path,
    index: &ExperienceIndex,
) -> Result<(), MemoryError> {
    write_json(&index_path(memory_dir), index)
}

pub(crate) fn write_lexical_file(
    memory_dir: &Path,
    lexical: &LexicalIndex,
) -> Result<(), MemoryError> {
    write_json(&lexical_path(memory_dir), lexical)
}

/// Compute lexical index statistics from entries.
pub fn compute_index_stats(entries: &[ExperienceIndexEntry]) -> LexicalIndexStats {
    let mut df: HashMap<String, u32> = HashMap::new();
    let field_names = ["title", "keywords", "problem_patterns", "path", "category"];
    let mut length_sums: HashMap<&str, f64> = HashMap::new();
    for entry in entries {
        let fields = entry_fields(entry);
        let mut document_terms = HashSet::new();
        for (name, text) in fields {
            let tokens = tokenize_field(&text);
            *length_sums.entry(name).or_insert(0.0_f64) += tokens.len() as f64;
            for token in tokens {
                document_terms.insert(token);
            }
        }
        for term in document_terms {
            *df.entry(term).or_insert(0_u32) += 1_u32;
        }
    }
    let total = entries.len() as f64;
    let mut avg_field_length = HashMap::new();
    for name in field_names {
        let sum = length_sums.get(name).copied().unwrap_or(0.0_f64);
        let average = if total > 0.0_f64 {
            sum / total
        } else {
            0.0_f64
        };
        avg_field_length.insert(name.to_owned(), average);
    }
    LexicalIndexStats {
        df,
        avg_field_length,
        total_entries: u32::try_from(entries.len()).unwrap_or(u32::MAX),
    }
}

pub(crate) fn entry_fields(entry: &ExperienceIndexEntry) -> [(&'static str, String); 5] {
    [
        ("title", entry.title.clone()),
        ("keywords", entry.keywords.join(" ")),
        ("problem_patterns", entry.problem_patterns.join(" ")),
        ("path", entry.filename.clone()),
        ("category", entry.category.as_str().to_owned()),
    ]
}

fn scan_experience_files(memory_dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(memory_dir) else {
        return Vec::new();
    };
    let mut files: Vec<PathBuf> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            path.is_file()
                && path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| {
                        name.starts_with("experience_")
                            && name.to_ascii_lowercase().ends_with(".md")
                    })
        })
        .collect();
    files.sort();
    files
}

fn existing_entries(memory_dir: &Path) -> HashMap<String, ExperienceIndexEntry> {
    read_index_state(memory_dir)
        .map(|read| {
            read.index
                .entries
                .into_iter()
                .map(|entry| (entry.filename.clone(), entry))
                .collect()
        })
        .unwrap_or_default()
}

/// Full V2 rebuild writing both index files.
pub fn rebuild_index(memory_dir: &str) -> Result<(), MemoryError> {
    let dir = Path::new(memory_dir);
    if !dir.is_dir() {
        return Err(MemoryError::DirUnavailable);
    }
    let existing = existing_entries(dir);
    let mut entries = Vec::new();
    for path in scan_experience_files(dir) {
        let Some(filename) = path.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        let Ok(text) = fs::read_to_string(&path) else {
            continue;
        };
        if let Ok(parsed) = parse_experience_frontmatter(&text)
            && !parsed.unknown_fields.is_empty()
        {
            agent_telemetry::event!(Warn, "memory_experience_frontmatter_unknown_fields");
            warn!(
                field_count = parsed.unknown_fields.len(),
                "memory_experience_frontmatter_unknown_fields"
            );
        }
        let Some(mut entry) = build_v2_entry(filename, &text) else {
            continue;
        };
        if let Some(previous) = existing.get(filename) {
            entry.updated_at = previous.updated_at.clone();
            entry.low_quality_recall_count = previous.low_quality_recall_count;
            entry.positive_feedback = previous.positive_feedback;
        }
        entries.push(entry);
    }
    let stats = compute_index_stats(&entries);
    let now = now_ms().to_string();
    let index = ExperienceIndex {
        last_updated: now.clone(),
        last_refined: None,
        active_count: u32::try_from(entries.len()).unwrap_or(u32::MAX),
        archived_count: 0_u32,
        entries: entries.clone(),
        corrupted: false,
    };
    let lexical = LexicalIndex {
        last_updated: now,
        last_refined: None,
        active_count: index.active_count,
        archived_count: 0_u32,
        entries,
        df: stats.df,
        avg_field_length: stats.avg_field_length,
        total_entries: stats.total_entries,
        corrupted: false,
    };
    write_index_file(dir, &index)?;
    write_lexical_file(dir, &lexical)?;
    Ok(())
}

struct LockGuard {
    path: PathBuf,
    _file: File,
}

impl Drop for LockGuard {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

fn acquire_lock(memory_dir: &Path) -> Result<LockGuard, MemoryError> {
    let path = memory_dir.join(LOCK_FILE);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    for attempt in 0_u32..LOCK_RETRIES {
        match OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(file) => {
                return Ok(LockGuard { path, _file: file });
            }
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                if attempt + 1_u32 < LOCK_RETRIES {
                    thread::sleep(LOCK_RETRY_DELAY);
                }
            }
            Err(error) => return Err(error.into()),
        }
    }
    Err(MemoryError::LockFailed(
        "experience index lock unavailable".into(),
    ))
}

fn archived_count(memory_dir: &Path) -> u32 {
    let mut count = 0_u32;
    let archived = memory_dir.join(".archived");
    let Ok(categories) = fs::read_dir(&archived) else {
        return 0_u32;
    };
    for category in categories.flatten() {
        let Ok(entries) = fs::read_dir(category.path()) else {
            continue;
        };
        for entry in entries.flatten() {
            if entry.path().is_file() {
                count = count.saturating_add(1_u32);
            }
        }
    }
    count
}

/// Legacy rebuild (no type check, string updatedAt, archived count, lock, penalty ladder).
pub fn rebuild_experience_index(memory_dir: &str) -> Result<(), MemoryError> {
    let dir = Path::new(memory_dir);
    if !dir.is_dir() {
        return Err(MemoryError::DirUnavailable);
    }
    let _lock = acquire_lock(dir)?;
    let existing = existing_entries(dir);
    let mut entries = Vec::new();
    for path in scan_experience_files(dir) {
        let Some(filename) = path.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        let Ok(text) = fs::read_to_string(&path) else {
            continue;
        };
        let Some(mut entry) = build_legacy_entry(filename, &text, mtime_ms(&path)) else {
            continue;
        };
        if let Some(previous) = existing.get(filename) {
            entry.low_quality_recall_count = previous.low_quality_recall_count;
            entry.positive_feedback = previous.positive_feedback;
        }
        let penalty = low_quality_penalty(entry.low_quality_recall_count);
        entry.quality_score = (entry.quality_score + penalty).max(0.0_f64);
        entries.push(entry);
    }
    let index = ExperienceIndex {
        last_updated: now_ms().to_string(),
        last_refined: None,
        active_count: u32::try_from(entries.len()).unwrap_or(u32::MAX),
        archived_count: archived_count(dir),
        entries,
        corrupted: false,
    };
    write_index_file(dir, &index)
}

/// Read the experience index, healing missing/corrupt indexes and backfilling low-quality counts.
pub fn read_experience_index(
    memory_dir: &str,
    stats: Option<&MemoryStatsService>,
) -> Result<ExperienceIndex, MemoryError> {
    let dir = Path::new(memory_dir);
    let mut read = read_index_state(dir)?;
    if read.status != IndexStatus::Ok {
        rebuild_index(memory_dir)?;
        read = read_index_state(dir)?;
        if read.status != IndexStatus::Ok {
            return Ok(read.index);
        }
    }
    if !read.missing_low_quality.is_empty() {
        let stats_map = stats
            .and_then(|service| service.read_memory_stats(memory_dir).ok())
            .unwrap_or_default();
        for entry in &mut read.index.entries {
            if read.missing_low_quality.contains(&entry.filename) {
                let count = stats_map
                    .get(&entry.filename)
                    .or_else(|| {
                        Path::new(&entry.filename)
                            .file_name()
                            .and_then(|name| name.to_str())
                            .and_then(|name| stats_map.get(name))
                    })
                    .map(|stat| stat.low_quality_recall_count.max(0))
                    .unwrap_or(0);
                entry.low_quality_recall_count = u32::try_from(count).unwrap_or(0_u32);
            }
        }
        write_index_file(dir, &read.index)?;
        if let Ok(mut lexical) = read_lexical_state(dir)
            && lexical.status == IndexStatus::Ok
        {
            lexical.index.entries = read.index.entries.clone();
            lexical.index.active_count = read.index.active_count;
            lexical.index.archived_count = read.index.archived_count;
            lexical.index.last_updated = read.index.last_updated.clone();
            write_lexical_file(dir, &lexical.index)?;
        }
    }
    Ok(read.index)
}

/// Read the lexical index, healing missing/corrupt content via rebuild.
pub fn read_lexical_index(memory_dir: &str) -> Result<LexicalIndex, MemoryError> {
    let dir = Path::new(memory_dir);
    let mut read = read_lexical_state(dir)?;
    if read.status != IndexStatus::Ok {
        rebuild_index(memory_dir)?;
        read = read_lexical_state(dir)?;
    }
    Ok(read.index)
}

/// Whether an experience index carries the corruption marker.
pub fn is_index_corrupted(index: &ExperienceIndex) -> bool {
    index.corrupted
}

/// Mutate index entries under the index lock and persist both index files when present.
pub(crate) fn mutate_index<F>(memory_dir: &Path, mutate: F) -> Result<ExperienceIndex, MemoryError>
where
    F: FnOnce(&mut ExperienceIndex),
{
    let _lock = acquire_lock(memory_dir)?;
    let mut read = read_index_state(memory_dir)?;
    if read.status == IndexStatus::Corrupted || read.status == IndexStatus::Missing {
        rebuild_index(&memory_dir.to_string_lossy())?;
        read = read_index_state(memory_dir)?;
    }
    let mut index = read.index;
    mutate(&mut index);
    write_index_file(memory_dir, &index)?;
    if let Ok(mut lexical) = read_lexical_state(memory_dir)
        && lexical.status == IndexStatus::Ok
    {
        lexical.index.entries = index.entries.clone();
        lexical.index.active_count = index.active_count;
        lexical.index.archived_count = index.archived_count;
        lexical.index.last_updated = index.last_updated.clone();
        write_lexical_file(memory_dir, &lexical.index)?;
    }
    Ok(index)
}

/// Sorted entries with pagination helpers for listing.
pub(crate) fn sorted_entries(index: &ExperienceIndex) -> Vec<&ExperienceIndexEntry> {
    let mut entries: Vec<&ExperienceIndexEntry> = index.entries.iter().collect();
    entries.sort_by(|left, right| {
        right
            .updated_at
            .to_string()
            .cmp(&left.updated_at.to_string())
            .then_with(|| left.filename.cmp(&right.filename))
    });
    entries
}
