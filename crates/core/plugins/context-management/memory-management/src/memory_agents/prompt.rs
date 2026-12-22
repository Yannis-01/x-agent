//! Agent memory prompt assembly, index validation and file listing.

use std::{
    fs,
    path::{Path, PathBuf},
};

use context_management_contracts::memory::{
    IoError, MemoryError, MemoryFileInfo, MemoryFilesResult, MemoryType,
};
use tracing::warn;

use crate::memory_agents::path::normalize_path;

/// Parsed minimal frontmatter for agent memory files.
#[derive(Debug, Clone, Default)]
pub(crate) struct AgentFrontmatter {
    pub(crate) globs: Option<Vec<String>>,
}

pub(crate) fn parse_frontmatter(text: &str) -> Result<AgentFrontmatter, String> {
    let mut lines = text.lines();
    let Some(first) = lines.next() else {
        return Ok(AgentFrontmatter::default());
    };
    if first.trim_end_matches('\r').trim() != "---" {
        return Ok(AgentFrontmatter::default());
    }
    let mut yaml = String::new();
    let mut closed = false;
    for line in lines.take(29_usize) {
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
        return Ok(AgentFrontmatter::default());
    };
    let get = |key: &str| map.get(serde_yaml::Value::String(key.into()));
    let globs = get("paths")
        .or_else(|| get("globs"))
        .and_then(|value| match value {
            serde_yaml::Value::String(single) if !single.trim().is_empty() => {
                Some(vec![single.trim().to_owned()])
            }
            serde_yaml::Value::Sequence(items) => {
                let values: Vec<String> = items
                    .iter()
                    .filter_map(|item| item.as_str().map(str::trim).map(str::to_owned))
                    .filter(|item| !item.is_empty())
                    .collect();
                (!values.is_empty()).then_some(values)
            }
            _ => None,
        });
    Ok(AgentFrontmatter { globs })
}

pub(crate) fn strip_frontmatter(text: &str) -> &str {
    let mut lines = text.split_inclusive('\n');
    match lines.next() {
        Some(first) if first.trim_end_matches(['\r', '\n']).trim() == "---" => {
            let mut offset = first.len();
            for line in lines.take(30_usize) {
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

fn strip_html_comments(text: &str) -> String {
    let mut output = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find("<!--") {
        output.push_str(&rest[..start]);
        let after = &rest[start + 4_usize..];
        match after.find("-->") {
            Some(end) => rest = &after[end + 3_usize..],
            None => return output,
        }
    }
    output.push_str(rest);
    output
}

pub(crate) fn processed_content(text: &str) -> String {
    strip_html_comments(strip_frontmatter(text))
        .trim()
        .to_owned()
}

fn mtime_ms(path: &Path) -> Option<i64> {
    let modified = fs::metadata(path)
        .and_then(|metadata| metadata.modified())
        .ok()?;
    let millis = modified
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?
        .as_millis();
    i64::try_from(millis).ok()
}

/// Ensure memory directory exists, swallowing errors for fire-and-forget callers.
pub(crate) fn ensure_memory_dir(memory_dir: &Path) -> Result<(), MemoryError> {
    fs::create_dir_all(memory_dir)?;
    Ok(())
}

fn pointer_target(line: &str) -> Option<&str> {
    let trimmed = line.trim();
    let start = trimmed.strip_prefix("- [")?;
    let close = start.find("](")?;
    let rest = &start[close + 2_usize..];
    let end = rest.find(')')?;
    let target = rest[..end].trim();
    if target.is_empty()
        || target.starts_with("http://")
        || target.starts_with("https://")
        || !target.to_ascii_lowercase().ends_with(".md")
    {
        return None;
    }
    Some(target)
}

/// Remove dangling pointers from `MEMORY.md`, returning the removed count.
pub(crate) fn validate_memory_index(memory_dir: &Path) -> Result<usize, MemoryError> {
    let index_path = memory_dir.join("MEMORY.md");
    let content = match fs::read_to_string(&index_path) {
        Ok(content) => content,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(0_usize);
        }
        Err(error) => return Err(error.into()),
    };
    let mut removed = 0_usize;
    let retained: Vec<&str> = content
        .lines()
        .filter(|line| {
            let Some(target) = pointer_target(line) else {
                return true;
            };
            let candidate = normalize_path(&memory_dir.join(target));
            if candidate.is_file() {
                true
            } else {
                removed += 1_usize;
                false
            }
        })
        .collect();
    if removed > 0_usize {
        let mut output = retained.join("\n");
        if content.ends_with('\n') && !output.is_empty() {
            output.push('\n');
        }
        fs::write(&index_path, output)?;
    }
    Ok(removed)
}

/// Fire-and-forget directory creation and dangling-index cleanup.
pub(crate) fn spawn_background_maintenance(memory_dir: PathBuf) {
    let result = std::thread::Builder::new()
        .name("agent-memory-maintenance".into())
        .spawn(move || {
            if let Err(error) = ensure_memory_dir(&memory_dir) {
                agent_telemetry::event!(Warn, "agent_memory_maintenance_dir_create_failed");
                warn!(
                    error = error.kind(),
                    "agent_memory_maintenance_dir_create_failed"
                );
                return;
            }
            if let Err(error) = validate_memory_index(&memory_dir) {
                agent_telemetry::event!(Warn, "agent_memory_maintenance_index_validate_failed");
                warn!(
                    error = error.kind(),
                    "agent_memory_maintenance_index_validate_failed"
                );
            }
        });
    if let Err(error) = result {
        agent_telemetry::event!(Warn, "agent_memory_maintenance_thread_spawn_failed");
        warn!(
            error = ?error.kind(),
            "agent_memory_maintenance_thread_spawn_failed"
        );
    }
}

/// Build the agent memory prompt with scope note.
pub(crate) fn build_agent_prompt(memory_dir: &Path, scope_note: &str) -> String {
    let index_path = memory_dir.join("MEMORY.md");
    let entry = fs::read_to_string(&index_path)
        .map(|content| content.trim().to_owned())
        .unwrap_or_default();
    let memory_dir_text = memory_dir.to_string_lossy();
    let entry_section = if entry.is_empty() {
        "(currently empty, new memories will appear here)".to_owned()
    } else {
        entry
    };
    format!(
        "# Agent memory\n\n\
         {scope_note}\n\n\
         You have a persistent agent memory directory at `{memory_dir_text}`.\n\n\
         ## MEMORY.md\n\n{entry_section}\n"
    )
}

/// List markdown memory files in one directory (recursive, hidden entries skipped).
pub(crate) fn list_memory_files(
    memory_dir: &Path,
    limit: Option<u32>,
    offset: Option<u32>,
) -> Result<MemoryFilesResult, MemoryError> {
    if !memory_dir.is_dir() {
        return Ok(MemoryFilesResult {
            files: Vec::new(),
            total: 0_u32,
            offset: offset.unwrap_or(0_u32),
            limit,
            has_more: false,
        });
    }
    let mut paths = Vec::new();
    collect_markdown(memory_dir, &mut paths);
    paths.sort();
    let total = u32::try_from(paths.len()).unwrap_or(u32::MAX);
    let offset_value = offset.unwrap_or(0_u32);
    let limit_value = limit.map(|value| value.min(500_u32));
    let start = usize::try_from(offset_value).unwrap_or(usize::MAX);
    let filtered: Vec<MemoryFileInfo> = paths
        .into_iter()
        .skip(start)
        .take(
            limit_value
                .map(|value| value as usize)
                .unwrap_or(usize::MAX),
        )
        .filter_map(|path| read_memory_file(&path).ok())
        .collect();
    let has_more = start.saturating_add(filtered.len()) < paths_total(memory_dir);
    Ok(MemoryFilesResult {
        files: filtered,
        total,
        offset: offset_value,
        limit: limit_value,
        has_more,
    })
}

fn paths_total(memory_dir: &Path) -> usize {
    let mut paths = Vec::new();
    collect_markdown(memory_dir, &mut paths);
    paths.len()
}

fn collect_markdown(directory: &Path, output: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(directory) else {
        return;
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
            collect_markdown(&path, output);
        } else if file_type.is_file()
            && path
                .extension()
                .and_then(|extension| extension.to_str())
                .is_some_and(|extension| extension.eq_ignore_ascii_case("md"))
        {
            output.push(path);
        }
    }
}

pub(crate) fn relative_name(root: &Path, path: &Path) -> String {
    let relative = path.strip_prefix(root).unwrap_or(path);
    relative
        .components()
        .filter_map(|component| match component {
            std::path::Component::Normal(part) => Some(part.to_string_lossy().into_owned()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("/")
}

pub(crate) fn read_memory_file(path: &Path) -> Result<MemoryFileInfo, MemoryError> {
    if !path.is_file() {
        return Err(MemoryError::Io(IoError {
            kind: "notfound".into(),
            message: "agent memory file not found".into(),
        }));
    }
    let raw = fs::read_to_string(path)?;
    let frontmatter = parse_frontmatter(&raw).map_err(MemoryError::Internal)?;
    Ok(MemoryFileInfo {
        path: normalize_path(path).to_string_lossy().into_owned(),
        r#type: MemoryType::AgentMemory,
        content: processed_content(&raw),
        parent: None,
        globs: frontmatter.globs,
        content_differs_from_disk: None,
        raw_content: None,
        mtime_ms: mtime_ms(path),
        recall_count: None,
    })
}

pub(crate) fn resolve_child(root: &Path, filename: &str) -> Result<PathBuf, MemoryError> {
    if filename.trim().is_empty() {
        return Err(MemoryError::PathForbidden(
            "empty agent memory filename".into(),
        ));
    }
    let raw = Path::new(filename);
    if raw.is_absolute()
        || raw.components().any(|component| {
            matches!(
                component,
                std::path::Component::ParentDir | std::path::Component::RootDir
            )
        })
    {
        return Err(MemoryError::PathForbidden(
            "agent memory filename must be relative".into(),
        ));
    }
    let candidate = normalize_path(&root.join(raw));
    if !crate::memory_agents::path::within(&candidate, root) {
        return Err(MemoryError::PathForbidden(
            "agent memory path escapes scope directory".into(),
        ));
    }
    Ok(candidate)
}

pub(crate) fn scope_note(scope: AgentMemoryScope) -> &'static str {
    match scope {
        AgentMemoryScope::User => "keep learnings general since they apply across all projects",
        AgentMemoryScope::Project => "tailor your memories to this project",
        AgentMemoryScope::Local => "tailor your memories to this project and machine",
    }
}

use context_management_contracts::memory::AgentMemoryScope;
