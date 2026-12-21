//! Extraction fork port and pure extraction prompt assembly.

use std::path::Path;

use context_management_contracts::BoxFuture;
use context_management_contracts::memory::{MemoryHeader, MemoryTranscriptMessage, MessageRole};

/// Extraction request passed to the fork executor.
#[derive(Debug, Clone)]
pub struct ExtractionRequest {
    /// Session id.
    pub session_id: String,
    /// Session working directory.
    pub directory: String,
    /// Memory directory.
    pub memory_dir: String,
    /// Extraction prompt (eligible delta + manifest + instructions).
    pub prompt: String,
    /// Maximum turns for the extractor subagent.
    pub max_turns: u32,
    /// Idle timeout in milliseconds.
    pub idle_timeout_ms: i64,
    /// Allowed tool names.
    pub allowed_tools: Vec<String>,
}

/// Extraction outcome returned by an executor.
#[derive(Debug, Clone, Default)]
pub struct ExtractionOutcome {
    /// Topic files written by the extractor.
    pub written_files: Vec<String>,
    /// Optional summary text.
    pub summary: Option<String>,
}

/// Forked extraction executor port.
pub trait ForkExecutor: Send + Sync {
    /// Run one memory extraction fork.
    fn extract<'a>(
        &'a self,
        request: ExtractionRequest,
    ) -> BoxFuture<'a, Result<ExtractionOutcome, context_management_contracts::memory::MemoryError>>;
}

/// No-op executor for tests.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoopForkExecutor;

impl ForkExecutor for NoopForkExecutor {
    fn extract<'a>(
        &'a self,
        _: ExtractionRequest,
    ) -> BoxFuture<'a, Result<ExtractionOutcome, context_management_contracts::memory::MemoryError>>
    {
        Box::pin(async { Ok(ExtractionOutcome::default()) })
    }
}

/// Format eligible delta messages for the extractor prompt.
pub fn format_eligible_delta(messages: &[MemoryTranscriptMessage]) -> String {
    let mut lines = Vec::new();
    for message in messages {
        let role = match message.role {
            MessageRole::User => "user",
            MessageRole::Assistant => "assistant",
            _ => "other",
        };
        if !message.text.trim().is_empty() {
            lines.push(format!("[{role}] {}", message.text.trim()));
        }
    }
    lines.join("\n")
}

/// Format the directory manifest for the extractor prompt.
pub fn format_manifest(headers: &[MemoryHeader]) -> String {
    if headers.is_empty() {
        return "(memory directory currently has no topic files)".to_owned();
    }
    headers
        .iter()
        .map(|header| {
            let kind = header.r#type.map(|kind| kind.as_str()).unwrap_or("unknown");
            format!(
                "- {} [{}] {}",
                header.filename,
                kind,
                header.description.trim()
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Build the extraction prompt for workspace memory.
pub fn build_extract_prompt(
    memory_dir: &str,
    eligible_delta: &[MemoryTranscriptMessage],
    headers: &[MemoryHeader],
) -> String {
    let delta = format_eligible_delta(eligible_delta);
    let manifest = format_manifest(headers);
    format!(
        "You are extracting durable workspace memories from the recent conversation.\n\
Memory directory: {memory_dir}\n\n\
Extract only durable, reusable facts worth remembering. Do not save secrets or temporary state.\n\
Save in two steps:\n1. Write a topic Markdown file inside the memory directory with YAML frontmatter (type/description).\n2. Append a short pointer line to MEMORY.md: `- [description](file.md) — summary`.\n\
Only write inside the memory directory.\n\n\
## Existing memory files\n{manifest}\n\n\
## Recent conversation\n{delta}\n"
    )
}

/// Extraction prompt with explicit path reminder for a workspace directory.
pub fn build_extract_prompt_for_directory(
    directory: &str,
    memory_dir: &str,
    eligible_delta: &[MemoryTranscriptMessage],
    headers: &[MemoryHeader],
) -> String {
    let base = build_extract_prompt(memory_dir, eligible_delta, headers);
    format!("{base}\nWorkspace directory: {directory}\n")
}

/// Build the extraction system prompt used for the extractor subagent.
pub fn extractor_system_prompt(memory_dir: &str) -> String {
    format!(
        "You are a workspace memory extractor. Only use Read/Grep/Glob and write/edit files inside {memory_dir}. Never modify files outside the memory directory. ToolSearch is available for deferred tools."
    )
}

/// Filter executor returned paths to safe relative topic files inside the memory directory.
pub fn sanitize_written_paths(paths: &[String], memory_dir: &str) -> Vec<String> {
    let mut result: Vec<String> = paths
        .iter()
        .filter_map(|path| {
            let trimmed = path.trim();
            if trimmed.is_empty() {
                return None;
            }
            let candidate = Path::new(trimmed);
            let name = candidate
                .file_name()
                .and_then(|value| value.to_str())
                .unwrap_or_default();
            if name.eq_ignore_ascii_case("MEMORY.md")
                || name.starts_with('.')
                || !name.to_ascii_lowercase().ends_with(".md")
            {
                return None;
            }
            if candidate.is_absolute() {
                let dir_text = memory_dir.replace('\\', "/");
                let file_text = trimmed.replace('\\', "/");
                let prefix = format!("{}/", dir_text.trim_end_matches('/'));
                if !file_text.starts_with(&prefix) {
                    return None;
                }
                Some(file_text[prefix.len()..].to_owned())
            } else {
                let normalized = trimmed.replace('\\', "/");
                if normalized.contains("..") {
                    return None;
                }
                Some(normalized)
            }
        })
        .collect();
    result.sort();
    result.dedup();
    result
}
