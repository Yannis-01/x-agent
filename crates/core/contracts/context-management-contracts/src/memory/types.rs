//! Data models shared by the memory domain plugins.

use std::{
    collections::{HashMap, HashSet},
    fmt,
};

use core_contracts::CancellationToken;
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

/// Session file classification used by managed-memory detection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionFileType {
    /// Session memory Markdown file.
    SessionMemory,
    /// Session transcript JSONL file.
    SessionTranscript,
}

/// Failure kind for a memory I/O error.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IoError {
    /// Standard error kind name.
    pub kind: String,
    /// Human-readable error message.
    pub message: String,
}

impl From<std::io::Error> for IoError {
    fn from(error: std::io::Error) -> Self {
        Self {
            kind: format!("{:?}", error.kind()).to_ascii_lowercase(),
            message: error.to_string(),
        }
    }
}

/// Unified fail-soft memory domain error.
#[derive(Debug, Clone)]
pub enum MemoryError {
    /// Scan exceeded its time budget.
    ScanTimeout,
    /// Directory is unavailable.
    DirUnavailable,
    /// Index is missing, corrupt or rebuilding.
    IndexUnavailable,
    /// Statistics file is unavailable.
    StatsUnavailable,
    /// File I/O error.
    Io(IoError),
    /// Path is outside an allowed boundary.
    PathForbidden(String),
    /// File lock retries were exhausted.
    LockFailed(String),
    /// Internal failure.
    Internal(String),
}

impl MemoryError {
    /// Stable snake_case kind used by logs and JSON.
    pub fn kind(&self) -> &'static str {
        match self {
            Self::ScanTimeout => "scan_timeout",
            Self::DirUnavailable => "dir_unavailable",
            Self::IndexUnavailable => "index_unavailable",
            Self::StatsUnavailable => "stats_unavailable",
            Self::Io(_) => "io",
            Self::PathForbidden(_) => "path_forbidden",
            Self::LockFailed(_) => "lock_failed",
            Self::Internal(_) => "internal",
        }
    }

    /// Detail message for variants carrying one.
    pub fn message(&self) -> Option<String> {
        match self {
            Self::Io(error) => Some(error.message.clone()),
            Self::PathForbidden(message) | Self::LockFailed(message) | Self::Internal(message) => {
                Some(message.clone())
            }
            _ => None,
        }
    }
}

impl fmt::Display for MemoryError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let text = match self {
            Self::ScanTimeout => "memory scan timed out".to_owned(),
            Self::DirUnavailable => "memory directory unavailable".to_owned(),
            Self::IndexUnavailable => "memory index unavailable".to_owned(),
            Self::StatsUnavailable => "memory stats unavailable".to_owned(),
            Self::Io(error) => format!("memory io error: {}", error.message),
            Self::PathForbidden(message) => format!("path forbidden: {message}"),
            Self::LockFailed(message) => format!("memory lock failed: {message}"),
            Self::Internal(message) => format!("memory internal error: {message}"),
        };
        formatter.write_str(&text)
    }
}

impl std::error::Error for MemoryError {}

impl Serialize for MemoryError {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeMap;
        let mut map =
            serializer.serialize_map(Some(if self.message().is_some() { 2 } else { 1 }))?;
        map.serialize_entry("kind", self.kind())?;
        if let Some(message) = self.message() {
            map.serialize_entry("message", &message)?;
        }
        map.end()
    }
}

impl From<std::io::Error> for MemoryError {
    fn from(error: std::io::Error) -> Self {
        Self::Io(IoError::from(error))
    }
}

/// Relevant memory hit returned by the index contract.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RelevantMemory {
    /// Absolute path of the memory file.
    pub path: String,
    /// File modification time in Unix milliseconds.
    pub mtime_ms: i64,
    /// Original description.
    pub description: String,
    /// Normalized relevance score in `[0, 1]`.
    pub score_ratio: f64,
}

/// Options for a relevant-memory query.
#[derive(Clone, Default)]
pub struct FindRelevantMemoriesOptions {
    /// Cancellation token passed to the query.
    pub cancel_signal: Option<CancellationToken>,
    /// Paths already surfaced in the session.
    pub already_surfaced: HashSet<String>,
    /// Query chain identifier for diagnostics.
    pub query_chain_id: Option<String>,
    /// Types/layers excluded from recall (for example `persistent`).
    pub exclude_types: HashSet<String>,
}

impl fmt::Debug for FindRelevantMemoriesOptions {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("FindRelevantMemoriesOptions")
            .field("has_cancel_signal", &self.cancel_signal.is_some())
            .field("already_surfaced", &self.already_surfaced.len())
            .field("query_chain_id", &self.query_chain_id)
            .field("exclude_types", &self.exclude_types)
            .finish()
    }
}

/// FTS5 query hit.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Fts5Match {
    /// File name relative to the memory directory.
    pub filename: String,
    /// Absolute file path.
    pub filepath: String,
    /// Original description.
    pub description: String,
    /// Memory kind.
    pub r#type: String,
    /// Raw combined score.
    pub score: f64,
    /// Score normalized to the best candidate.
    pub normalized_score: f64,
}

/// FTS5 index entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryIndexEntry {
    /// File name relative to the memory directory.
    pub filename: String,
    /// Original description.
    pub description: String,
    /// Memory body content.
    pub content: String,
    /// Memory kind.
    pub r#type: String,
    /// Optional memory layer.
    pub layer: Option<String>,
}

/// Workspace memory query.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MemoryFilesQuery {
    /// Requested target directory.
    pub directory: String,
    /// Optional workspace identifier.
    pub workspace: Option<String>,
    /// Page size (max 500, unlimited when absent).
    pub limit: Option<u32>,
    /// Page offset (default 0).
    pub offset: Option<u32>,
}

/// Paginated workspace memory file list.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MemoryFilesResult {
    /// Files in this page.
    pub files: Vec<MemoryFileInfo>,
    /// Total file count before pagination.
    pub total: u32,
    /// Current page offset.
    pub offset: u32,
    /// Page size; `None` means unlimited.
    pub limit: Option<u32>,
    /// Whether more files exist beyond this page.
    pub has_more: bool,
}

/// Directory scan options.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ScanOptions {
    /// Scan timeout budget in milliseconds (default 2000).
    pub timeout_ms: Option<u32>,
    /// Maximum headers returned (default 150).
    pub max_files: Option<usize>,
    /// Whether to include recall statistics.
    pub include_stats: Option<bool>,
}

/// Memory file listing options.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MemoryFilesOptions {
    /// Page size.
    pub limit: Option<usize>,
    /// Page offset.
    pub offset: Option<usize>,
    /// Include conditional rules.
    pub include_conditional: Option<bool>,
}

/// Session-byte budget for relevant memories.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RelevantMemoriesConfig {
    /// Maximum session bytes (61440).
    pub max_session_bytes: u32,
}

impl Default for RelevantMemoriesConfig {
    fn default() -> Self {
        Self {
            max_session_bytes: 61_440_u32,
        }
    }
}

/// Paths surfaced in a session and total bytes injected.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SurfacedMemories {
    /// Surfaced paths.
    pub paths: HashSet<String>,
    /// Total injected bytes.
    pub total_bytes: u64,
}

/// Memory attachment payload shared by recall injection points.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryAttachment {
    /// Attachment type (`relevant_memories` or `nested_memory`).
    pub r#type: String,
    /// Source memory file path.
    pub source: String,
    /// Rendered desc-only line.
    pub content: String,
    /// Optional memory header.
    pub header: Option<MemoryHeader>,
}

/// Prefetch handle metadata.
#[derive(Debug, Clone)]
pub struct PrefetchHandle {
    /// Session key.
    pub session_key: String,
    /// Cancellation token for this prefetch.
    pub cancel_signal: CancellationToken,
    /// Settled timestamp in milliseconds, when completed.
    pub settled_at_ms: Option<u64>,
    /// Collection iteration that consumed the handle.
    pub consumed_at_iteration: Option<u64>,
}

/// Per-file usage record stored in `_recallStats.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct MemoryStatEntry {
    /// Number of times the memory was recalled.
    #[serde(alias = "recallCount")]
    pub recall_count: i32,
    /// Last access time in Unix milliseconds.
    #[serde(alias = "lastAccessedAtMs")]
    pub last_accessed_at_ms: u64,
    /// Number of low-quality feedback events.
    #[serde(alias = "lowQualityRecallCount")]
    pub low_quality_recall_count: i32,
    /// Last negative feedback time in Unix milliseconds.
    #[serde(alias = "lastNegativeFeedbackAtMs")]
    pub last_negative_feedback_at_ms: u64,
    /// Last positive feedback time in Unix milliseconds.
    #[serde(default, alias = "lastPositiveFeedbackAtMs")]
    pub last_positive_feedback_at_ms: u64,
    /// Legacy low-quality hit count field.
    #[serde(
        default,
        rename = "lowQualityHitCount",
        alias = "low_quality_hit_count"
    )]
    pub low_quality_hit_count: i32,
}

/// Per-file statistics map for one memory directory.
pub type MemoryStats = HashMap<String, MemoryStatEntry>;

/// Reason passed to `degrade_memory_stat`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DegradeReason {
    /// Negative user feedback.
    NegativeFeedback,
}

/// Recall-shape telemetry snapshot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecallShape {
    /// Number of tracked files.
    pub total_files: u32,
    /// Total recall count.
    pub total_recalls: i64,
    /// Number of files with at least one recall.
    pub files_with_recalls: u32,
    /// Number of files never recalled.
    pub files_never_recalled: u32,
}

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
