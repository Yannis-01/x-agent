//! memory-workspace listing, scan, recall attachment and prefetch types.

use std::collections::HashSet;

use core_contracts::CancellationToken;
use serde::{Deserialize, Serialize};

use crate::memory::common::types::{MemoryFileInfo, MemoryHeader};

/// Session file classification used by managed-memory detection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionFileType {
    /// Session memory Markdown file.
    SessionMemory,
    /// Session transcript JSONL file.
    SessionTranscript,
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
