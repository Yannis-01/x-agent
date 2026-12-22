//! Eligible delta construction, covered ranges and memory write mutual exclusion.

use std::{
    collections::HashMap,
    path::{Component, Path, PathBuf},
};

use context_management_contracts::memory::{CoveredRange, MemoryToolCall, MemoryTranscriptMessage};

fn filter_covered(raw_delta: &[MemoryTranscriptMessage], covered: &CoveredRange) -> Vec<bool> {
    let positions: HashMap<&str, usize> = raw_delta
        .iter()
        .enumerate()
        .map(|(index, message)| (message.id.as_str(), index))
        .collect();
    let mut excluded = vec![false; raw_delta.len()];
    for (start, end) in &covered.ranges {
        let start_index = positions.get(start.as_str()).copied();
        let end_index = positions.get(end.as_str()).copied();
        match (start_index, end_index) {
            (Some(start_index), Some(end_index)) => {
                let (low, high) = if start_index <= end_index {
                    (start_index, end_index)
                } else {
                    (end_index, start_index)
                };
                for item in excluded.iter_mut().take(high + 1_usize).skip(low) {
                    *item = true;
                }
            }
            (Some(index), None) | (None, Some(index)) => excluded[index] = true,
            (None, None) => {}
        }
    }
    if let Some(cursor) = covered.cursor_uuid.as_deref()
        && let Some(&cursor_index) = positions.get(cursor)
    {
        for item in excluded.iter_mut().take(cursor_index + 1_usize) {
            *item = true;
        }
    }
    excluded
}

/// Construct eligible delta in fixed order: covered range → runtime wrapper → memory_saved.
pub fn construct_eligible_delta(
    raw_delta: &[MemoryTranscriptMessage],
    covered: &CoveredRange,
) -> Vec<MemoryTranscriptMessage> {
    let excluded = filter_covered(raw_delta, covered);
    raw_delta
        .iter()
        .enumerate()
        .filter(|(index, message)| !excluded[*index] && message.role.is_user_or_assistant())
        .map(|(_, message)| message.clone())
        .filter(|message| message.subtype.as_deref() != Some("memory_saved"))
        .collect()
}

/// Append one covered range pair (independent records, never merged).
pub fn record_covered_range(covered: &mut CoveredRange, start_uuid: &str, end_uuid: &str) {
    covered
        .ranges
        .push((start_uuid.to_owned(), end_uuid.to_owned()));
}

/// Clean covered ranges pointing to messages no longer present.
pub fn cleanup_before_cursor(covered: &mut CoveredRange, remaining_ids: &[String]) {
    let remaining: std::collections::HashSet<&str> =
        remaining_ids.iter().map(String::as_str).collect();
    covered.ranges.retain(|(start, end)| {
        remaining.contains(start.as_str()) && remaining.contains(end.as_str())
    });
}

/// Reconcile the cursor after compaction.
pub fn reconcile_covered_range(
    covered: &CoveredRange,
    new_anchor_uuid: Option<&str>,
    remaining_ids: &[String],
) -> CoveredRange {
    let Some(anchor) = new_anchor_uuid else {
        return CoveredRange::default();
    };
    let found = remaining_ids.iter().any(|id| id == anchor);
    if !found {
        return CoveredRange::default();
    }
    let mut next = covered.clone();
    next.cursor_uuid = Some(anchor.to_owned());
    cleanup_before_cursor(&mut next, remaining_ids);
    next
}

/// Advance the cursor to the last message of an extraction and record its range.
pub fn advance_cursor(covered: &mut CoveredRange, delta: &[MemoryTranscriptMessage]) {
    let Some(first) = delta.first() else {
        return;
    };
    let Some(last) = delta.last() else {
        return;
    };
    record_covered_range(covered, &first.id, &last.id);
    covered.cursor_uuid = Some(last.id.clone());
}

fn lexical_normalize(path: &Path) -> PathBuf {
    let mut output = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Prefix(prefix) => output.push(prefix.as_os_str()),
            Component::RootDir => output.push(component.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                if !output.pop() && !path.is_absolute() {
                    output.push("..");
                }
            }
            Component::Normal(part) => output.push(part),
        }
    }
    output
}

fn path_key(path: &Path) -> String {
    let normalized = lexical_normalize(path);
    let text = normalized.to_string_lossy().replace('\\', "/");
    if cfg!(windows) {
        text.to_ascii_lowercase()
    } else {
        text
    }
}

/// Whether `file` is inside `directory` after lexical normalization.
pub fn path_within_directory(directory: &str, file: &str) -> bool {
    let dir = path_key(Path::new(directory));
    let file = path_key(Path::new(file));
    if dir.is_empty() || file.is_empty() {
        return false;
    }
    if file == dir {
        return true;
    }
    let dir_with_separator = if dir.ends_with('/') {
        dir
    } else {
        format!("{dir}/")
    };
    file.starts_with(&dir_with_separator)
}

fn is_memory_write_tool(tool: &MemoryToolCall) -> bool {
    matches!(tool.name.as_str(), "Write" | "Edit")
}

/// Whether the delta contains a main-agent write/edit inside the memory directory.
pub fn has_memory_writes_since(delta: &[MemoryTranscriptMessage], memory_dir: &str) -> bool {
    delta.iter().any(|message| {
        message.tool_calls.iter().any(|tool| {
            is_memory_write_tool(tool)
                && tool
                    .file_path
                    .as_deref()
                    .is_some_and(|file| path_within_directory(memory_dir, file))
        })
    })
}
