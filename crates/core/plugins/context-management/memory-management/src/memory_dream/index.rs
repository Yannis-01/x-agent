//! Local experience index rebuild, MEMORY.md validation and file snapshots for dream.

use std::{
    collections::{HashMap, HashSet},
    fs,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

use context_management_contracts::memory::{
    ExperienceCategory, ExperienceIndex, ExperienceIndexEntry, ExperienceNature, LexicalIndex,
    LexicalIndexStats, MemoryError, TierLevel,
};

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|duration| i64::try_from(duration.as_millis()).ok())
        .unwrap_or(0_i64)
}

fn split_frontmatter(text: &str) -> Option<&str> {
    let mut lines = text.split_inclusive('\n');
    let first = lines.next()?;
    if first.trim_end_matches(['\r', '\n']).trim() != "---" {
        return None;
    }
    let start = first.len();
    let mut offset = start;
    for line in lines.take(200_usize) {
        let line_start = offset;
        offset += line.len();
        if line.trim_end_matches(['\r', '\n']).trim() == "---" {
            let end = line_start;
            return text.get(start..end);
        }
    }
    None
}

fn string_list(value: Option<&serde_yaml::Value>) -> Vec<String> {
    match value {
        Some(serde_yaml::Value::Sequence(items)) => items
            .iter()
            .filter_map(|item| item.as_str().map(str::trim).map(str::to_owned))
            .filter(|item| !item.is_empty())
            .collect(),
        Some(serde_yaml::Value::String(single)) => single
            .split(',')
            .map(str::trim)
            .filter(|item| !item.is_empty())
            .map(str::to_owned)
            .collect(),
        _ => Vec::new(),
    }
}

fn parse_entry(filename: &str, text: &str) -> Option<ExperienceIndexEntry> {
    let block = split_frontmatter(text)?;
    let value: serde_yaml::Value = serde_yaml::from_str(block).ok()?;
    let map = value.as_mapping()?;
    let get = |key: &str| map.get(serde_yaml::Value::String(key.into()));
    let kind = get("type").and_then(serde_yaml::Value::as_str)?;
    if !kind.eq_ignore_ascii_case("experience") {
        return None;
    }
    let category = get("category")
        .and_then(serde_yaml::Value::as_str)
        .and_then(ExperienceCategory::parse)?;
    let nature = get("nature")
        .and_then(serde_yaml::Value::as_str)
        .and_then(ExperienceNature::parse)?;
    let tier = get("tier")
        .and_then(serde_yaml::Value::as_str)
        .and_then(TierLevel::parse)?;
    let title = get("title")
        .or_else(|| get("name"))
        .and_then(serde_yaml::Value::as_str)
        .unwrap_or(filename)
        .trim()
        .to_owned();
    let quality_score = get("qualityScore")
        .or_else(|| get("quality_score"))
        .and_then(serde_yaml::Value::as_f64)
        .unwrap_or(0.0_f64);
    Some(ExperienceIndexEntry {
        filename: filename.to_owned(),
        title,
        category,
        nature,
        tier,
        quality_score,
        keywords: string_list(get("keywords")),
        problem_patterns: string_list(get("problemPatterns").or_else(|| get("problem_patterns"))),
        updated_at: serde_json::Value::from(now_ms()),
        low_quality_recall_count: 0_u32,
        positive_feedback: false,
    })
}

fn is_cjk(character: char) -> bool {
    matches!(
        character as u32,
        0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xF900..=0xFAFF | 0x20000..=0x2FA1F
    )
}

/// Tokenize a field (ASCII words lowercased + CJK bigrams).
pub fn tokenize_field(text: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut ascii = String::new();
    let mut cjk: Vec<char> = Vec::new();
    let flush_ascii = |buffer: &mut String, output: &mut Vec<String>| {
        if buffer.len() > 1_usize {
            output.push(buffer.to_ascii_lowercase());
        }
        buffer.clear();
    };
    let flush_cjk = |buffer: &mut Vec<char>, output: &mut Vec<String>| {
        if buffer.len() >= 2_usize {
            for pair in buffer.windows(2) {
                output.push(pair.iter().collect());
            }
        }
        buffer.clear();
    };
    for character in text.chars() {
        if character.is_ascii_alphanumeric() {
            flush_cjk(&mut cjk, &mut tokens);
            ascii.push(character);
        } else if is_cjk(character) {
            flush_ascii(&mut ascii, &mut tokens);
            cjk.push(character);
        } else {
            flush_ascii(&mut ascii, &mut tokens);
            flush_cjk(&mut cjk, &mut tokens);
        }
    }
    flush_ascii(&mut ascii, &mut tokens);
    flush_cjk(&mut cjk, &mut tokens);
    tokens
}

fn field_texts(entry: &ExperienceIndexEntry) -> [(&'static str, String); 5] {
    [
        ("title", entry.title.clone()),
        ("keywords", entry.keywords.join(" ")),
        ("problem_patterns", entry.problem_patterns.join(" ")),
        ("path", entry.filename.clone()),
        ("category", entry.category.as_str().to_owned()),
    ]
}

fn compute_stats(entries: &[ExperienceIndexEntry]) -> LexicalIndexStats {
    let mut df: HashMap<String, u32> = HashMap::new();
    let mut sums: HashMap<&'static str, f64> = HashMap::new();
    let fields = ["title", "keywords", "problem_patterns", "path", "category"];
    for entry in entries {
        let mut seen = HashSet::new();
        for (name, text) in field_texts(entry) {
            let tokens = tokenize_field(&text);
            *sums.entry(name).or_insert(0.0_f64) += tokens.len() as f64;
            for token in tokens {
                seen.insert(token);
            }
        }
        for token in seen {
            *df.entry(token).or_insert(0_u32) += 1_u32;
        }
    }
    let total = entries.len() as f64;
    let mut avg_field_length = HashMap::new();
    for name in fields {
        let sum = sums.get(name).copied().unwrap_or(0.0_f64);
        avg_field_length.insert(
            name.to_owned(),
            if total > 0.0_f64 {
                sum / total
            } else {
                0.0_f64
            },
        );
    }
    LexicalIndexStats {
        df,
        avg_field_length,
        total_entries: u32::try_from(entries.len()).unwrap_or(u32::MAX),
    }
}

fn read_existing(memory_dir: &Path) -> ExperienceIndex {
    fs::read(memory_dir.join("_experienceIndex.json"))
        .ok()
        .and_then(|bytes| serde_json::from_slice::<ExperienceIndex>(&bytes).ok())
        .unwrap_or_default()
}

/// Rebuild `_experienceIndex.json` and `lexical-v1.json` locally.
pub fn rebuild_experience_index_files(memory_dir: &str) -> Result<(), MemoryError> {
    let root = Path::new(memory_dir);
    if !root.is_dir() {
        return Err(MemoryError::DirUnavailable);
    }
    let existing = read_existing(root);
    let existing_map: HashMap<String, ExperienceIndexEntry> = existing
        .entries
        .into_iter()
        .map(|entry| (entry.filename.clone(), entry))
        .collect();
    let mut files: Vec<PathBuf> = fs::read_dir(root)
        .map_err(MemoryError::from)?
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            path.is_file()
                && path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| {
                        name.to_ascii_lowercase().starts_with("experience_")
                            && name.to_ascii_lowercase().ends_with(".md")
                    })
        })
        .collect();
    files.sort();
    let mut entries = Vec::new();
    for path in files {
        let Some(filename) = path.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        let Ok(text) = fs::read_to_string(&path) else {
            continue;
        };
        let Some(mut entry) = parse_entry(filename, &text) else {
            continue;
        };
        if let Some(previous) = existing_map.get(filename) {
            entry.updated_at = previous.updated_at.clone();
            entry.low_quality_recall_count = previous.low_quality_recall_count;
            entry.positive_feedback = previous.positive_feedback;
        }
        entries.push(entry);
    }
    let stats = compute_stats(&entries);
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
    write_json(&root.join("_experienceIndex.json"), &index)?;
    write_json(&root.join("lexical-v1.json"), &lexical)?;
    Ok(())
}

fn write_json<T: serde::Serialize>(path: &Path, value: &T) -> Result<(), MemoryError> {
    let bytes = serde_json::to_vec_pretty(value)
        .map_err(|error| MemoryError::Internal(error.to_string()))?;
    fs::write(path, bytes)?;
    Ok(())
}

fn pointer_target(line: &str) -> Option<&str> {
    let trimmed = line.trim();
    let rest = trimmed.strip_prefix("- [")?;
    let close = rest.find("](")?;
    let after = &rest[close + 2_usize..];
    let end = after.find(')')?;
    let target = after[..end].trim();
    if target.is_empty()
        || target.starts_with("http://")
        || target.starts_with("https://")
        || !target.to_ascii_lowercase().ends_with(".md")
    {
        return None;
    }
    Some(target.split('#').next().unwrap_or(target))
}

/// Validate MEMORY.md pointer lines and remove dangling pointers.
pub fn validate_memory_index(memory_dir: &str) -> Result<usize, MemoryError> {
    let root = Path::new(memory_dir);
    let index_path = root.join("MEMORY.md");
    let content = match fs::read_to_string(&index_path) {
        Ok(content) => content,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(0_usize),
        Err(error) => return Err(error.into()),
    };
    let mut kept = Vec::new();
    let mut removed = 0_usize;
    for line in content.lines() {
        if let Some(target) = pointer_target(line) {
            let target_path = PathBuf::from(target);
            let resolved = if target_path.is_absolute() {
                target_path
            } else {
                root.join(target_path)
            };
            if !resolved.exists() {
                removed += 1_usize;
                continue;
            }
        }
        kept.push(line);
    }
    if removed == 0_usize {
        return Ok(0_usize);
    }
    let mut output = kept.join("\n");
    if content.ends_with('\n') {
        output.push('\n');
    }
    fs::write(index_path, output)?;
    Ok(removed)
}

/// Read an experience index file, returning empty when missing or corrupt.
pub fn read_index_file(memory_dir: &str) -> ExperienceIndex {
    let root = Path::new(memory_dir);
    fs::read(root.join("_experienceIndex.json"))
        .ok()
        .and_then(|bytes| serde_json::from_slice::<ExperienceIndex>(&bytes).ok())
        .unwrap_or_default()
}

fn mtime_ms(metadata: &fs::Metadata) -> i64 {
    metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .and_then(|duration| i64::try_from(duration.as_millis()).ok())
        .unwrap_or(0_i64)
}

/// Snapshot memory markdown files (relative name -> mtime, size).
pub fn snapshot_memory_files(memory_dir: &str) -> HashMap<String, (i64, u64)> {
    let mut snapshot = HashMap::new();
    let Ok(entries) = fs::read_dir(memory_dir) else {
        return snapshot;
    };
    for entry in entries.flatten() {
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if !file_type.is_file() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') || !name.to_ascii_lowercase().ends_with(".md") {
            continue;
        }
        if let Ok(metadata) = entry.metadata() {
            snapshot.insert(name, (mtime_ms(&metadata), metadata.len()));
        }
    }
    snapshot
}

/// Changed topic files between two snapshots (excluding MEMORY.md).
pub fn diff_changed_files(
    before: &HashMap<String, (i64, u64)>,
    after: &HashMap<String, (i64, u64)>,
) -> Vec<String> {
    let mut changed: Vec<String> = after
        .iter()
        .filter(|(name, state)| {
            !name.eq_ignore_ascii_case("MEMORY.md")
                && before.get(*name).is_none_or(|previous| previous != *state)
        })
        .map(|(name, _)| name.clone())
        .collect();
    changed.sort();
    changed
}

/// Memory type label from frontmatter for memory-management/memory.write events.
pub fn memory_type_of_file(path: &Path) -> String {
    let Ok(text) = fs::read_to_string(path) else {
        return "project".to_owned();
    };
    let Some(block) = split_frontmatter(&text) else {
        return "project".to_owned();
    };
    let Ok(value) = serde_yaml::from_str::<serde_yaml::Value>(block) else {
        return "project".to_owned();
    };
    value
        .as_mapping()
        .and_then(|map| map.get(serde_yaml::Value::String("type".into())))
        .and_then(serde_yaml::Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or("project")
        .to_owned()
}
