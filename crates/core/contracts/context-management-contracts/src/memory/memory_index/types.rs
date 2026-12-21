//! memory-index contract data types.

use std::collections::HashSet;
use std::fmt;

use core_contracts::CancellationToken;
use serde::{Deserialize, Serialize};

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
