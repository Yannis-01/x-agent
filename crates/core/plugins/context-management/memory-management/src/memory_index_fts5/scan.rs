//! Directory scanning and frontmatter parsing for index maintenance.

use std::{
    collections::HashSet,
    fs,
    path::{Path, PathBuf},
    time::{Instant, SystemTime, UNIX_EPOCH},
};

use context_management_contracts::memory::{MemoryError, MemoryFrontmatterType, MemoryLayer};

/// Parsed frontmatter fields relevant to memory indexing.
#[derive(Debug, Clone, Default)]
pub(crate) struct Frontmatter {
    pub kind: Option<MemoryFrontmatterType>,
    pub description: String,
    pub layer: Option<MemoryLayer>,
}

/// Scanned markdown file metadata.
#[derive(Debug, Clone)]
pub(crate) struct ScannedFile {
    pub filename: String,
    pub filepath: PathBuf,
    pub mtime_ms: i64,
}

/// Parsed memory file ready for indexing.
#[derive(Debug, Clone)]
pub(crate) struct IndexFile {
    pub filename: String,
    pub filepath: PathBuf,
    pub mtime_ms: i64,
    pub original_description: String,
    pub description_tokens: String,
    pub content_tokens: String,
    pub kind: String,
    pub layer: Option<String>,
}

pub(crate) fn mtime_ms(time: SystemTime) -> i64 {
    time.duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|duration| i64::try_from(duration.as_millis()).ok())
        .unwrap_or(0_i64)
}

pub(crate) fn dir_stamp(dir: &Path) -> Result<u128, MemoryError> {
    let metadata = fs::metadata(dir).map_err(|_| MemoryError::DirUnavailable)?;
    let time = metadata
        .modified()
        .map_err(|_| MemoryError::DirUnavailable)?;
    Ok(time
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0_u128))
}

/// Parse YAML frontmatter from the first 30 lines. Files without a leading
/// `---` have empty frontmatter; malformed frontmatter is rejected.
pub(crate) fn parse_frontmatter(text: &str) -> Result<Frontmatter, String> {
    let mut lines = text.lines();
    let Some(first) = lines.next() else {
        return Ok(Frontmatter::default());
    };
    if first.trim_end_matches('\r').trim() != "---" {
        return Ok(Frontmatter::default());
    }
    let mut yaml = String::new();
    let mut closed = false;
    for line in lines.take(29) {
        if line.trim_end_matches('\r').trim() == "---" {
            closed = true;
            break;
        }
        yaml.push_str(line.trim_end_matches('\r'));
        yaml.push('\n');
    }
    if !closed {
        return Err("unterminated frontmatter".into());
    }
    let value: serde_yaml::Value =
        serde_yaml::from_str(&yaml).map_err(|error| error.to_string())?;
    let Some(map) = value.as_mapping() else {
        return Ok(Frontmatter::default());
    };
    let get = |key: &str| map.get(serde_yaml::Value::String(key.into()));
    let kind = get("type")
        .and_then(serde_yaml::Value::as_str)
        .and_then(MemoryFrontmatterType::parse);
    let description = get("description")
        .and_then(serde_yaml::Value::as_str)
        .unwrap_or_default()
        .trim()
        .to_owned();
    let layer = get("layer")
        .and_then(serde_yaml::Value::as_str)
        .and_then(MemoryLayer::parse);
    Ok(Frontmatter {
        kind,
        description,
        layer,
    })
}

/// Return the body after frontmatter, or the full text when no frontmatter exists.
pub(crate) fn body_after_frontmatter(text: &str) -> &str {
    let mut lines = text.split_inclusive('\n');
    match lines.next() {
        Some(first) if first.trim_end_matches(['\r', '\n']).trim() == "---" => {
            let mut offset = first.len();
            for line in lines.take(30) {
                offset += line.len();
                if line.trim_end_matches(['\r', '\n']).trim() == "---" {
                    return text.get(offset.min(text.len())..).unwrap_or("");
                }
            }
            text
        }
        _ => text,
    }
}

fn relative_filename(dir: &Path, path: &Path) -> String {
    let relative = path.strip_prefix(dir).unwrap_or(path);
    let parts: Vec<String> = relative
        .components()
        .filter_map(|component| match component {
            std::path::Component::Normal(part) => Some(part.to_string_lossy().into_owned()),
            _ => None,
        })
        .collect();
    parts.join("/")
}

/// Scan markdown files recursively, excluding MEMORY.md, hidden files,
/// `.archive` and non-markdown files. Returns `(files, timed_out)`.
pub(crate) fn scan_markdown_files(
    memory_dir: &Path,
    deadline: Instant,
    skip_memory_md: bool,
) -> Result<(Vec<ScannedFile>, bool), MemoryError> {
    let mut files = Vec::new();
    let mut pending = vec![memory_dir.to_path_buf()];
    let mut visited = HashSet::new();
    while let Some(directory) = pending.pop() {
        if Instant::now() >= deadline {
            return Ok((Vec::new(), true));
        }
        if !visited.insert(directory.clone()) {
            continue;
        }
        let entries = match fs::read_dir(&directory) {
            Ok(entries) => entries,
            Err(_) if directory == memory_dir => return Err(MemoryError::DirUnavailable),
            Err(_) => continue,
        };
        for entry in entries.flatten() {
            if Instant::now() >= deadline {
                return Ok((Vec::new(), true));
            }
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with('.') || name == ".archive" {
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
            if !extension.eq_ignore_ascii_case("md") {
                continue;
            }
            if skip_memory_md && name.eq_ignore_ascii_case("MEMORY.md") {
                continue;
            }
            let Ok(metadata) = entry.metadata() else {
                continue;
            };
            let mtime_ms = metadata.modified().map(mtime_ms).unwrap_or(0_i64);
            files.push(ScannedFile {
                filename: relative_filename(memory_dir, &path),
                filepath: path,
                mtime_ms,
            });
        }
    }
    files.sort_by(|left, right| left.filename.cmp(&right.filename));
    Ok((files, false))
}

/// Load index entries for rebuild/reconcile, skipping experience files and
/// malformed frontmatter. Returns `None` when the scan deadline expires.
pub(crate) fn load_index_entries(
    memory_dir: &Path,
    deadline: Instant,
) -> Result<Option<Vec<IndexFile>>, MemoryError> {
    let (files, timed_out) = scan_markdown_files(memory_dir, deadline, true)?;
    if timed_out {
        return Ok(None);
    }
    let mut entries = Vec::new();
    for file in files {
        if Instant::now() >= deadline {
            return Ok(None);
        }
        if let Some(entry) = read_index_file(&file) {
            entries.push(entry);
        }
    }
    if Instant::now() >= deadline {
        return Ok(None);
    }
    Ok(Some(entries))
}

/// Read and parse one scanned file into an index entry. Returns `None` for
/// unreadable, malformed or experience files.
pub(crate) fn read_index_file(file: &ScannedFile) -> Option<IndexFile> {
    let text = fs::read_to_string(&file.filepath).ok()?;
    let frontmatter = parse_frontmatter(&text).ok()?;
    if frontmatter.kind == Some(MemoryFrontmatterType::Experience) {
        return None;
    }
    let body = body_after_frontmatter(&text);
    let kind = frontmatter
        .kind
        .map(|kind| kind.as_str().to_owned())
        .unwrap_or_else(|| "unknown".into());
    let description = frontmatter.description.clone();
    Some(IndexFile {
        filename: file.filename.clone(),
        filepath: file.filepath.clone(),
        mtime_ms: file.mtime_ms,
        original_description: description.clone(),
        description_tokens: tokenize_text(&description),
        content_tokens: tokenize_text(body),
        kind,
        layer: frontmatter.layer.map(|layer| layer.as_str().to_owned()),
    })
}

fn tokenize_text(text: &str) -> String {
    crate::memory_index_fts5::tokenize::tokenize_for_indexing(text).join(" ")
}
