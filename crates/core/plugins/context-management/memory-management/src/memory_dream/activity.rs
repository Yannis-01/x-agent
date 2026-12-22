//! Dream activity collection and pure-string report generation.

use std::{
    collections::{BTreeSet, HashSet},
    fs,
    path::Path,
    sync::LazyLock,
};

use context_management_contracts::memory::{
    DreamActivity, ExperienceIndex, MemoryError, MemoryStats,
};
use regex::Regex;
use tracing::warn;

static ARCHIVE_TARGET_RE: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"([A-Za-z0-9_-]+\.md)").ok());

fn updated_key(value: &serde_json::Value) -> String {
    match value {
        serde_json::Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}

fn collect_archive_files(root: &Path, output: &mut Vec<std::path::PathBuf>) {
    let archived = root.join(".archived");
    let Ok(entries) = fs::read_dir(&archived) else {
        return;
    };
    let mut pending: Vec<std::path::PathBuf> =
        entries.flatten().map(|entry| entry.path()).collect();
    while let Some(path) = pending.pop() {
        let Ok(file_type) = fs::metadata(&path).map(|meta| meta.file_type()) else {
            continue;
        };
        if file_type.is_dir() {
            if let Ok(children) = fs::read_dir(&path) {
                pending.extend(children.flatten().map(|entry| entry.path()));
            }
        } else if file_type.is_file() {
            output.push(path);
        }
    }
}

fn archive_targets(content: &str) -> Vec<String> {
    let annotated = content.lines().any(|line| {
        let lower = line.to_ascii_lowercase();
        lower.contains("archived")
            || lower.contains("superseded by")
            || lower.contains("replaced by")
            || line.contains('→')
    });
    if !annotated {
        return Vec::new();
    }
    let Some(regex) = ARCHIVE_TARGET_RE.as_ref() else {
        return Vec::new();
    };
    regex
        .find_iter(content)
        .map(|matched| matched.as_str().to_owned())
        .collect()
}

/// Collect dream activity from before/after indexes, archived files and statistics.
pub fn collect_activity(
    memory_dir: &str,
    since_ms: i64,
    before: &ExperienceIndex,
    after: &ExperienceIndex,
    stats: &MemoryStats,
) -> DreamActivity {
    let before_map: std::collections::HashMap<&str, String> = before
        .entries
        .iter()
        .map(|entry| (entry.filename.as_str(), updated_key(&entry.updated_at)))
        .collect();
    let after_map: std::collections::HashMap<&str, String> = after
        .entries
        .iter()
        .map(|entry| (entry.filename.as_str(), updated_key(&entry.updated_at)))
        .collect();
    let mut activity = DreamActivity::default();
    let mut files: BTreeSet<String> = BTreeSet::new();
    for entry in &after.entries {
        files.insert(entry.filename.clone());
        match before_map.get(entry.filename.as_str()) {
            None => {
                activity.extracted = activity.extracted.saturating_add(1_u32);
                activity.extracted_files.push(entry.filename.clone());
            }
            Some(previous) if *previous != updated_key(&entry.updated_at) => {
                activity.refined = activity.refined.saturating_add(1_u32);
            }
            _ => {}
        }
    }
    let mut disappeared = 0_u32;
    for entry in &before.entries {
        if !after_map.contains_key(entry.filename.as_str()) {
            disappeared = disappeared.saturating_add(1_u32);
            files.insert(entry.filename.clone());
        }
    }
    let new_names: HashSet<&str> = activity
        .extracted_files
        .iter()
        .map(String::as_str)
        .collect();
    let mut archives = Vec::new();
    collect_archive_files(Path::new(memory_dir), &mut archives);
    for archive in archives {
        let Ok(content) = fs::read_to_string(&archive) else {
            continue;
        };
        if let Some(name) = archive.file_name().and_then(|value| value.to_str()) {
            files.insert(name.to_owned());
        }
        let targets = archive_targets(&content);
        if targets
            .iter()
            .any(|target| new_names.contains(target.as_str()))
        {
            activity.merged = activity.merged.saturating_add(1_u32);
        } else {
            activity.archived = activity.archived.saturating_add(1_u32);
        }
    }
    if activity.archived == 0_u32 && activity.merged == 0_u32 && disappeared > 0_u32 {
        activity.archived = disappeared;
    }
    activity.files = files.into_iter().collect();
    let since = since_ms.max(0_i64) as u64;
    for (filename, entry) in stats {
        let positive = entry.last_positive_feedback_at_ms > since;
        let negative = entry.last_negative_feedback_at_ms > since;
        if positive {
            activity.feedback_positive = activity.feedback_positive.saturating_add(1_u32);
        }
        if negative {
            activity.feedback_negative = activity.feedback_negative.saturating_add(1_u32);
        }
        if positive || negative {
            activity.feedback_affected.push(filename.clone());
        }
        if entry.low_quality_recall_count >= 3_i32 {
            activity.skipped.push(filename.clone());
        }
    }
    activity.feedback_affected.sort();
    activity.skipped.sort();
    activity
}

/// Generate the report text by pure string assembly.
pub fn generate_report(activity: &DreamActivity) -> String {
    let mut lines = Vec::new();
    lines.push("# Dream Consolidation Report".to_owned());
    lines.push(String::new());
    lines.push("## Overview".to_owned());
    lines.push(format!(
        "Extracted: {}, Refined: {}, Merged: {}, Archived: {}",
        activity.extracted, activity.refined, activity.merged, activity.archived
    ));
    lines.push(String::new());
    lines.push("## Extraction".to_owned());
    if activity.extracted == 0_u32 {
        lines.push("No new experiences were extracted.".to_owned());
    } else {
        lines.push(format!("Extracted {} experiences:", activity.extracted));
        for file in &activity.extracted_files {
            lines.push(format!("- {file}"));
        }
    }
    lines.push(String::new());
    lines.push("## Refinement".to_owned());
    lines.push(format!(
        "Refined: {}, Merged: {}, Archived: {}",
        activity.refined, activity.merged, activity.archived
    ));
    lines.push(String::new());
    lines.push("## Feedback".to_owned());
    if activity.feedback_positive == 0_u32 && activity.feedback_negative == 0_u32 {
        lines.push("No feedback detected.".to_owned());
    } else {
        lines.push(format!(
            "Positive feedback: {}, Negative feedback: {}",
            activity.feedback_positive, activity.feedback_negative
        ));
    }
    lines.push(String::new());
    lines.push("## Quality Observations".to_owned());
    if activity.skipped.is_empty() {
        lines.push("No low-quality experiences observed.".to_owned());
    } else {
        for file in &activity.skipped {
            lines.push(format!("- Low-quality experience: {file}"));
        }
    }
    lines.push(String::new());
    lines.push("## Follow-up Items".to_owned());
    if activity.feedback_negative > 0_u32
        || !activity.skipped.is_empty()
        || activity.extracted > 5_u32
    {
        if activity.feedback_negative > 0_u32 {
            lines.push("- Review negative feedback affected experiences.".to_owned());
        }
        if !activity.skipped.is_empty() {
            lines.push("- Consider archiving low-quality experiences.".to_owned());
        }
        if activity.extracted > 5_u32 {
            lines.push("- Review newly extracted experiences for duplicates.".to_owned());
        }
    } else {
        lines.push("No quality issues detected".to_owned());
    }
    lines.join("\n")
}

/// Write the report to `dream-reports/<date>.md`, appending when the file exists.
pub fn write_report(memory_dir: &str, date: &str, report: &str) -> Result<(), MemoryError> {
    let reports_dir = Path::new(memory_dir).join("dream-reports");
    fs::create_dir_all(&reports_dir)?;
    let path = reports_dir.join(format!("{date}.md"));
    if path.exists() {
        let existing = fs::read_to_string(&path).unwrap_or_default();
        let mut content = existing;
        if !content.ends_with('\n') && !content.is_empty() {
            content.push('\n');
        }
        content.push_str("\n---\n\n");
        content.push_str(report);
        if !content.ends_with('\n') {
            content.push('\n');
        }
        if let Err(error) = fs::write(&path, content) {
            agent_telemetry::event!(Warn, "memory_dream_report_append_failed");
            warn!(
                target: "codeagent_memory_dream",
                error_kind = ?error.kind(),
                "memory_dream_report_append_failed"
            );
            return Err(error.into());
        }
    } else {
        fs::write(&path, format!("{report}\n"))?;
    }
    Ok(())
}
