//! Shared memory model, transcript and gate data types used across memory management plugins.

use serde::{Deserialize, Serialize};

/// Memory file discovery layer (seven-stage discovery).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub enum MemoryType {
    /// Managed configuration memory.
    Managed,
    /// User-level memory.
    User,
    /// Additional or `--add-dir` memory.
    Additional,
    /// Project-level memory.
    Project,
    /// Project-local memory.
    Local,
    /// Auto memory directory.
    AutoMem,
    /// Agent memory directory.
    AgentMemory,
}

/// Frontmatter memory kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MemoryFrontmatterType {
    /// User preference memory.
    User,
    /// Feedback memory.
    Feedback,
    /// Project memory.
    Project,
    /// Reference memory.
    Reference,
    /// Experience memory.
    Experience,
}

impl MemoryFrontmatterType {
    /// Parse a frontmatter `type` value case-insensitively.
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "user" => Some(Self::User),
            "feedback" => Some(Self::Feedback),
            "project" => Some(Self::Project),
            "reference" => Some(Self::Reference),
            "experience" => Some(Self::Experience),
            _ => None,
        }
    }

    /// Canonical snake_case name.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Feedback => "feedback",
            Self::Project => "project",
            Self::Reference => "reference",
            Self::Experience => "experience",
        }
    }
}

/// Frontmatter memory layer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MemoryLayer {
    /// Recalled per turn.
    Dynamic,
    /// Already injected through system prompt sections.
    Persistent,
}

impl MemoryLayer {
    /// Parse a frontmatter `layer` value case-insensitively.
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "dynamic" => Some(Self::Dynamic),
            "persistent" => Some(Self::Persistent),
            _ => None,
        }
    }

    /// Canonical snake_case name.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Dynamic => "dynamic",
            Self::Persistent => "persistent",
        }
    }
}

/// Memory header returned by directory scans.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryHeader {
    /// File name relative to the memory directory.
    pub filename: String,
    /// Last modification time in Unix milliseconds.
    pub mtime_ms: i64,
    /// Frontmatter description.
    pub description: String,
    /// Frontmatter memory kind.
    pub r#type: Option<MemoryFrontmatterType>,
    /// Number of recalls from memory statistics.
    pub recall_count: i64,
    /// Last access time in Unix milliseconds.
    pub last_accessed_at_ms: i64,
}

/// Directory scan result distinguishing timeout from a truly empty directory.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryScanResult {
    /// Scanned memory headers sorted by mtime descending.
    pub headers: Vec<MemoryHeader>,
    /// True when the scan budget expired.
    pub timed_out: bool,
}

/// Double-layer truncation result for `MEMORY.md`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct EntrypointTruncation {
    /// Truncated content (including warning when truncated).
    pub content: String,
    /// Number of lines in the result.
    pub line_count: usize,
    /// Number of bytes in the result.
    pub byte_count: usize,
    /// True when the line limit truncated content.
    pub was_line_truncated: bool,
    /// True when the byte limit truncated content.
    pub was_byte_truncated: bool,
}

/// Memory file metadata shown by the workspace panel.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryFileInfo {
    /// Absolute path of the file.
    pub path: String,
    /// Discovery layer type.
    pub r#type: MemoryType,
    /// Parsed content.
    pub content: String,
    /// Parent file when loaded through `@include`.
    pub parent: Option<String>,
    /// Frontmatter path globs for conditional rules.
    pub globs: Option<Vec<String>>,
    /// True when content differs from disk after processing.
    pub content_differs_from_disk: Option<bool>,
    /// Original content when transformed.
    pub raw_content: Option<String>,
    /// File modification time in Unix milliseconds.
    pub mtime_ms: Option<i64>,
    /// Recall count from memory statistics.
    pub recall_count: Option<i64>,
}

/// Alias used by interfaces that return a single memory file.
pub type MemoryFile = MemoryFileInfo;

/// Result of the model memory write gate.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "decision", rename_all = "snake_case")]
pub enum MemoryToolDecision {
    /// Tool call is allowed.
    Allow,
    /// Tool call is denied with a message.
    Deny {
        /// Denial message shown to the model.
        message: String,
    },
}

/// Message role for memory transcript messages.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MessageRole {
    #[default]
    User,
    Assistant,
    System,
    Tool,
    Attachment,
    Extension,
    CompactBoundary,
    RevertBoundary,
}

impl MessageRole {
    /// Whether the message is kept by the runtime wrapper filter.
    pub fn is_user_or_assistant(self) -> bool {
        matches!(self, Self::User | Self::Assistant)
    }
}

/// A tool call recorded in a transcript message.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryToolCall {
    /// Tool name, e.g. `Write` / `Edit`.
    pub name: String,
    /// Target file path when the tool carries one.
    #[serde(default)]
    pub file_path: Option<String>,
}

/// Transcript message used by gate/delta/experience/dream processing.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryTranscriptMessage {
    /// Stable message id or UUID.
    pub id: String,
    /// Message role.
    pub role: MessageRole,
    /// Plain text content.
    pub text: String,
    /// Timestamp in Unix milliseconds.
    #[serde(default)]
    pub timestamp_ms: i64,
    /// Optional subtype (e.g. `memory_saved`).
    #[serde(default)]
    pub subtype: Option<String>,
    /// Tool calls carried by the message.
    #[serde(default)]
    pub tool_calls: Vec<MemoryToolCall>,
}
