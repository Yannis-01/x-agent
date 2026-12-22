//! Session memory template, prompts, empty detection, compact truncation and notes files.
//!
//! 首轮注入经现有 `AttachmentCollectEvent`（`UserPromptSubmit`）附件 waterfall 完成：
//! 每个会话首次主线程用户提交时注入 `load_session_memory_prompt`，按会话去重并在
//! `SessionClosedEvent` 时清理。
//!
//! 休眠特性：`SESSION_MEMORY_GATE_ENABLED` 按设计硬编码为 false（无磁盘副作用）；首轮模板注入
//! 与 compact 笔记截断是独立通道，不受该休眠开关影响。

use std::{
    collections::HashSet,
    fs,
    path::{Path, PathBuf},
    sync::{Mutex, MutexGuard},
};

use context_management_contracts::memory::{
    MemoryError, SESSION_MEMORY_CHAPTERS, TruncationResult,
};
use context_management_contracts::session::{AttachmentMessage, AttachmentMessageExt};
use tracing::warn;

/// Session memory feature gate is hardcoded off (sleeping feature per design).
pub const SESSION_MEMORY_GATE_ENABLED: bool = false;
/// Session memory section character limit for compact truncation.
pub const COMPACT_SECTION_CHAR_LIMIT: usize = 8_000_usize;
/// Per-section token limit used in update prompt reminders.
pub const SECTION_TOKEN_LIMIT: u32 = 2_000_u32;
/// Total token limit before CRITICAL compaction reminder.
pub const TOTAL_TOKEN_LIMIT: u32 = 12_000_u32;
/// Attachment subtype for the first-turn session memory prompt.
pub const ATTACHMENT_SESSION_MEMORY_PROMPT: &str = "session_memory_prompt";

/// Built-in 10-section session memory template.
pub const DEFAULT_SESSION_MEMORY_TEMPLATE: &str = "\
# Session Title
_Write a short title for this session._

## Current State
_Describe the current state of the task and what is in progress._

## Task specification
_Record the user's request and acceptance criteria._

## Files and Functions
_List important files and functions touched or discovered._

## Workflow
_Describe the approach and commands used._

## Errors & Corrections
_Record errors, failed attempts and corrections._

## Codebase and System Documentation
_Record relevant architecture and system facts._

## Learnings
_Record durable learnings worth reusing._

## Key results
_Summarize outputs and verification evidence._

## Worklog
_Keep a concise chronological work log._
";

const UPDATE_PROMPT_TEMPLATE: &str = "\
Update the session memory notes in place using the Edit tool.
Target notes file: {{notesPath}}

Current notes:
<<<
{{currentNotes}}
>>>

Preserve every section heading and italic instruction line. Keep all edits incremental and concise.
";

/// Expand a leading tilde using the home directory.
fn default_home() -> PathBuf {
    std::env::home_dir().unwrap_or_default()
}

/// Resolve the session memory config directory (`~/.cac/session-memory/config`).
pub fn session_memory_config_dir(home_dir: Option<&str>) -> PathBuf {
    let base = home_dir.map(PathBuf::from).unwrap_or_else(default_home);
    base.join(".cac").join("session-memory").join("config")
}

/// Resolve the session memory base directory (`<home>/.cac/session-memory` or remote base).
pub fn session_memory_base(home_dir: Option<&str>) -> PathBuf {
    if let Some(remote) =
        crate::memory_auto_workspace::env_access::var("CODEAGENT3_REMOTE_MEMORY_DIR")
    {
        return PathBuf::from(remote).join("session-memory");
    }
    let base = home_dir.map(PathBuf::from).unwrap_or_else(default_home);
    base.join(".cac").join("session-memory")
}

/// Load the 10-section session memory prompt, preferring custom templates.
pub fn load_session_memory_prompt(home_dir: Option<&str>) -> String {
    let config_dir = session_memory_config_dir(home_dir);
    for name in ["template.md", "prompt.md"] {
        let path = config_dir.join(name);
        match fs::read_to_string(&path) {
            Ok(content) if !content.trim().is_empty() => return content,
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                agent_telemetry::event!(Warn, "session_memory_template_read_failed");
                warn!(
                    target: "codeagent_memory_auto_workspace",
                    error_kind = ?error.kind(),
                    "session_memory_template_read_failed"
                );
            }
        }
    }
    DEFAULT_SESSION_MEMORY_TEMPLATE.to_owned()
}

/// Build the muted first-turn attachment carrying the session memory prompt.
pub fn session_memory_prompt_attachment(home_dir: Option<&str>) -> AttachmentMessage {
    AttachmentMessage::text(
        ATTACHMENT_SESSION_MEMORY_PROMPT,
        load_session_memory_prompt(home_dir),
    )
    .with_is_mute(true)
}

/// Per-session dedup state for the first-turn session memory attachment.
#[derive(Debug, Default)]
pub struct SessionMemoryInjectionState {
    injected: Mutex<HashSet<String>>,
}

fn lock_injected(mutex: &Mutex<HashSet<String>>) -> MutexGuard<'_, HashSet<String>> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

impl SessionMemoryInjectionState {
    /// Claim the first-turn injection slot; returns true only for the first claim.
    pub fn claim(&self, session_id: &str) -> bool {
        lock_injected(&self.injected).insert(session_id.to_owned())
    }

    /// Clear dedup state when a session closes.
    pub fn clear(&self, session_id: &str) {
        lock_injected(&self.injected).remove(session_id);
    }

    /// Whether the session already received its first-turn injection.
    pub fn contains(&self, session_id: &str) -> bool {
        lock_injected(&self.injected).contains(session_id)
    }
}

/// Replace placeholders in a single pass (unknown variables remain unchanged).
pub fn substitute_variables(template: &str, current_notes: &str, notes_path: &str) -> String {
    let mut output = String::with_capacity(template.len() + current_notes.len());
    let mut rest = template;
    while let Some(index) = rest.find("{{") {
        output.push_str(&rest[..index]);
        rest = &rest[index..];
        let Some(close) = rest.find("}}") else {
            output.push_str(rest);
            return output;
        };
        let token = &rest[2_usize..close];
        match token {
            "currentNotes" => output.push_str(current_notes),
            "notesPath" => output.push_str(notes_path),
            _ => {
                output.push_str("{{");
                output.push_str(token);
                output.push_str("}}");
            }
        }
        rest = &rest[close + 2_usize..];
    }
    output.push_str(rest);
    output
}

/// Section size analysis result.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SectionAnalysis {
    /// Estimated total tokens (chars / 4).
    pub total_tokens: u32,
    /// Sections exceeding the per-section token limit.
    pub over_limit_sections: Vec<(String, u32)>,
}

fn split_sections(content: &str) -> Vec<(String, String)> {
    let mut sections: Vec<(String, String)> = Vec::new();
    let mut current_name = String::new();
    let mut current_body = String::new();
    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('#') {
            if !current_name.is_empty() || !current_body.trim().is_empty() {
                sections.push((current_name.clone(), current_body.clone()));
            }
            current_name = trimmed.trim_start_matches('#').trim().to_owned();
            current_body.clear();
        } else {
            current_body.push_str(line);
            current_body.push('\n');
        }
    }
    if !current_name.is_empty() || !current_body.trim().is_empty() {
        sections.push((current_name, current_body));
    }
    sections
}

/// Analyze per-section token sizes for update-prompt reminders.
pub fn analyze_section_sizes(content: &str) -> SectionAnalysis {
    let total_tokens = u32::try_from(content.chars().count() / 4_usize).unwrap_or(u32::MAX);
    let mut over_limit_sections = Vec::new();
    for (name, body) in split_sections(content) {
        let tokens = u32::try_from(body.chars().count() / 4_usize).unwrap_or(u32::MAX);
        if tokens > SECTION_TOKEN_LIMIT {
            over_limit_sections.push((name, tokens));
        }
    }
    SectionAnalysis {
        total_tokens,
        over_limit_sections,
    }
}

/// Build the session memory update prompt with size reminders.
pub fn build_session_memory_update_prompt(current_notes: &str, notes_path: &str) -> String {
    let mut prompt = substitute_variables(UPDATE_PROMPT_TEMPLATE, current_notes, notes_path);
    let analysis = analyze_section_sizes(current_notes);
    if !analysis.over_limit_sections.is_empty() {
        prompt.push_str("\nSections over the per-section token limit (2000 tokens):\n");
        for (name, tokens) in &analysis.over_limit_sections {
            prompt.push_str(&format!("- {name}: {tokens} tokens\n"));
        }
    }
    if analysis.total_tokens > TOTAL_TOKEN_LIMIT {
        prompt.push_str(
            "\nCRITICAL: Session memory total tokens exceed 12000. Compress aggressively; prioritize Current State and Errors & Corrections.\n",
        );
    }
    prompt
}

/// Detect whether session memory has no real content beyond the template.
pub fn is_session_memory_empty(content: &str) -> bool {
    let trimmed = content.trim();
    trimmed.is_empty() || trimmed == DEFAULT_SESSION_MEMORY_TEMPLATE.trim()
}

fn truncate_section_body(body: &str, limit: usize) -> String {
    if body.chars().count() <= limit {
        return body.to_owned();
    }
    let mut used = 0_usize;
    let mut output = String::new();
    for line in body.lines() {
        let line_chars = line.chars().count() + 1_usize;
        if used + line_chars > limit {
            break;
        }
        output.push_str(line);
        output.push('\n');
        used += line_chars;
    }
    if output.trim().is_empty() {
        output = body.chars().take(limit).collect();
    }
    output.push_str("[... section truncated for length ...]\n");
    output
}

/// Truncate each session memory section to <= 8000 chars on line boundaries.
pub fn truncate_session_memory(content: &str) -> TruncationResult {
    let sections = split_sections(content);
    if sections
        .iter()
        .all(|(_, body)| body.chars().count() <= COMPACT_SECTION_CHAR_LIMIT)
    {
        return TruncationResult {
            truncated_content: content.to_owned(),
            was_truncated: false,
        };
    }
    let mut output = String::new();
    let mut was_truncated = false;
    for (name, body) in sections {
        if !name.is_empty() {
            output.push_str("## ");
            output.push_str(&name);
            output.push('\n');
        }
        if body.chars().count() > COMPACT_SECTION_CHAR_LIMIT {
            was_truncated = true;
            output.push_str(&truncate_section_body(&body, COMPACT_SECTION_CHAR_LIMIT));
        } else {
            output.push_str(&body);
        }
    }
    TruncationResult {
        truncated_content: output,
        was_truncated,
    }
}

/// Truncate session memory per section for compact.
pub fn truncate_session_memory_for_compact(content: &str) -> String {
    truncate_session_memory(content).truncated_content
}

/// Resolve the session notes path for a session id under the session memory base.
pub fn session_notes_path(home_dir: &str, session_id: &str) -> PathBuf {
    session_memory_base(Some(home_dir)).join(format!("{session_id}.md"))
}

/// Read session notes from disk.
pub fn read_session_notes(path: &Path) -> Result<String, MemoryError> {
    Ok(fs::read_to_string(path)?)
}

/// Write session notes to disk (creates parent directories).
pub fn write_session_notes(path: &Path, content: &str) -> Result<(), MemoryError> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(path, content)?;
    Ok(())
}

/// Create the session notes file from the template when missing; return current content.
pub fn setup_session_memory_file(home_dir: &str, session_id: &str) -> Result<String, MemoryError> {
    let path = session_notes_path(home_dir, session_id);
    match fs::read_to_string(&path) {
        Ok(content) => Ok(content),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            write_session_notes(&path, DEFAULT_SESSION_MEMORY_TEMPLATE)?;
            Ok(DEFAULT_SESSION_MEMORY_TEMPLATE.to_owned())
        }
        Err(error) => Err(error.into()),
    }
}

/// Pure threshold decision for session memory extraction (sleeping feature).
pub fn should_extract_session_memory(
    initialized: bool,
    previous_tokens: u32,
    current_tokens: u32,
    tool_calls: u32,
    last_turn_has_tool_call: bool,
) -> bool {
    if !initialized {
        return current_tokens >= 10_000_u32;
    }
    let growth = current_tokens.saturating_sub(previous_tokens);
    if growth < 5_000_u32 {
        return false;
    }
    (tool_calls >= 3_u32) || !last_turn_has_tool_call
}

/// Session memory compact linkage: truncate non-empty notes and report whether changed.
pub fn compact_session_notes(
    home_dir: &str,
    session_id: &str,
) -> Result<Option<String>, MemoryError> {
    let path = session_notes_path(home_dir, session_id);
    let content = match fs::read_to_string(&path) {
        Ok(content) => content,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    if is_session_memory_empty(&content) {
        return Ok(None);
    }
    let truncated = truncate_session_memory_for_compact(&content);
    if truncated == content {
        return Ok(None);
    }
    write_session_notes(&path, &truncated)?;
    Ok(Some(truncated))
}

/// Section headings count sanity constant for tests.
pub const SESSION_MEMORY_SECTION_COUNT: usize = SESSION_MEMORY_CHAPTERS.len();
