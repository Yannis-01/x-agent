//! memory-index-fts5 FTS5 index entry and query hit types.

use serde::{Deserialize, Serialize};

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
