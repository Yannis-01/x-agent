//! Three-step experience extraction prompt, MEMORY.md validation and path helpers.

use std::{
    fs,
    path::{Path, PathBuf},
};

use context_management_contracts::memory::{MemoryError, MemoryTranscriptMessage, MessageRole};

const STRONG_TRIGGERS: &[&str] = &[
    "root cause",
    "根因",
    "根因分析",
    "非显而易见的错误",
    "通用修复模式",
    "架构决策",
    "反复踩坑",
    "workaround",
    "最佳实践",
];

const WEAK_TRIGGERS: &[&str] = &[
    "bug", "error", "fix", "test", "build", "配置", "报错", "构建", "测试",
];

const SECTIONS: &[&str] = &[
    "场景",
    "关键信号",
    "本质",
    "做法",
    "下次更快",
    "适用边界",
    "证据或例子",
];

const CATEGORIES: &[&str] = &[
    "coding-pattern",
    "architecture",
    "debugging",
    "testing",
    "workflow",
    "build-env",
    "agent-ops",
];

fn format_trajectory(messages: &[MemoryTranscriptMessage]) -> String {
    let mut lines = Vec::new();
    for message in messages {
        if !message.text.trim().is_empty() {
            let role = match message.role {
                MessageRole::User => "user",
                MessageRole::Assistant => "assistant",
                MessageRole::Tool => "tool",
                _ => "other",
            };
            lines.push(format!("[{role}] {}", message.text.trim()));
        }
    }
    if lines.is_empty() {
        "(empty trajectory)".to_owned()
    } else {
        lines.join("\n")
    }
}

/// Build the three-step experience extraction prompt.
pub fn build_experience_extract_prompt(
    memory_dir: &str,
    trajectory: &[MemoryTranscriptMessage],
    existing_experiences: &[String],
) -> String {
    let strong = STRONG_TRIGGERS.join(", ");
    let weak = WEAK_TRIGGERS.join(", ");
    let sections = SECTIONS.join(" / ");
    let categories = CATEGORIES.join(", ");
    let existing = if existing_experiences.is_empty() {
        "(none)".to_owned()
    } else {
        existing_experiences.join(", ")
    };
    format!(
        "You extract reusable experience memories from the following trajectory.\n\
Memory directory: {memory_dir}\n\
Existing experiences (avoid duplicates): {existing}\n\n\
Step 1: trigger judgment. strong trigger (any one of: {strong}) or weak trigger (at least 2 of: {weak}; stop without writing when there is no strong trigger and fewer than 3 weak triggers).\n\
Step 2: evidence anchoring pre-check, then 7-section template extraction ({sections}), four-step generalization, quality evaluation across 6 dimensions (reuse_expression 20 / executability 20 / evidence_sufficiency 15 / boundary_clarity 15 / retrievability 15 / signal_to_noise 15, discard when total <50), tier mapping S=85-100 A=70-84 B=50-69 C=30-49 D=0-29, categories: {categories}.\n\
Step 3: write experience_<category>_<slug>.md with YAML frontmatter and 7 sections; write at most {MAX_EXPERIENCES_PER_SESSION} experience per session; append a pointer line to MEMORY.md: `- [title](experience_<category>_<slug>.md) — summary`.\n\
Only write inside {memory_dir}; never delete files; do not fabricate evidence.\n\n\
Trajectory:\n{trajectory_text}\n",
        trajectory_text = format_trajectory(trajectory),
        MAX_EXPERIENCES_PER_SESSION =
            context_management_contracts::memory::MAX_EXPERIENCES_PER_SESSION,
    )
}

/// Whether a relative filename is an experience file.
pub fn is_experience_file(filename: &str) -> bool {
    let name = Path::new(filename)
        .file_name()
        .and_then(|value| value.to_str())
        .unwrap_or(filename);
    let name = name.trim();
    !name.starts_with('.')
        && name.to_ascii_lowercase().starts_with("experience_")
        && name.to_ascii_lowercase().ends_with(".md")
}

/// Find new experience files appearing between two snapshots.
pub fn extract_written_paths(before: &[String], after: &[String]) -> Vec<String> {
    let mut written: Vec<String> = after
        .iter()
        .filter(|candidate| {
            !before.iter().any(|previous| previous == *candidate)
                && is_experience_file(candidate)
                && !candidate.contains("..")
        })
        .cloned()
        .collect();
    written.sort();
    written.dedup();
    written
}

/// Filter executor-returned paths to safe experience files inside memory_dir.
pub fn sanitize_written_paths(paths: &[String], memory_dir: &str) -> Vec<String> {
    let mut result: Vec<String> = paths
        .iter()
        .filter_map(|path| {
            let trimmed = path.trim();
            if trimmed.is_empty() || trimmed.contains("..") {
                return None;
            }
            let candidate = Path::new(trimmed);
            let rel = if candidate.is_absolute() {
                let dir_text = memory_dir.replace('\\', "/");
                let file_text = trimmed.replace('\\', "/");
                let prefix = format!("{}/", dir_text.trim_end_matches('/'));
                file_text.strip_prefix(&prefix)?.to_owned()
            } else {
                trimmed.replace('\\', "/")
            };
            is_experience_file(&rel).then_some(rel)
        })
        .collect();
    result.sort();
    result.dedup();
    result
}

/// Snapshot experience files in memory_dir.
pub fn snapshot_experience_files(memory_dir: &str) -> Vec<String> {
    let root = Path::new(memory_dir);
    let mut names = Vec::new();
    let Ok(entries) = fs::read_dir(root) else {
        return names;
    };
    for entry in entries.flatten() {
        if !entry
            .file_type()
            .map(|kind| kind.is_file())
            .unwrap_or(false)
        {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        if is_experience_file(&name) {
            names.push(name);
        }
    }
    names.sort();
    names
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

/// Validate `MEMORY.md` pointer lines and remove dangling pointers.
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

/// Read existing experience filenames for anti-duplicate context.
pub fn read_existing_experiences(memory_dir: &str) -> Vec<String> {
    let root = Path::new(memory_dir);
    let index_path = root.join("_experienceIndex.json");
    if let Ok(bytes) = fs::read(&index_path)
        && let Ok(index) =
            serde_json::from_slice::<context_management_contracts::memory::ExperienceIndex>(&bytes)
    {
        let mut names: Vec<String> = index
            .entries
            .into_iter()
            .map(|entry| entry.filename)
            .collect();
        names.sort();
        return names;
    }
    snapshot_experience_files(memory_dir)
}

/// Build the experience extraction system prompt.
pub fn experience_system_prompt(memory_dir: &str) -> String {
    format!(
        "You are an experience memory extractor. Only use Read/Grep/Glob/Edit/Write inside {memory_dir}. Follow the three-step extraction prompt and write at most one experience file per session."
    )
}
