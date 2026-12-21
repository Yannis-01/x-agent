//! memory-auto-experience extraction state, frontmatter and product types.

use serde::{Deserialize, Serialize};

use crate::memory::common::types::MemoryTranscriptMessage;

/// Pending experience extraction context coalesced per session.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingContext {
    /// Session id.
    pub session_id: String,
    /// Memory directory.
    pub memory_dir: String,
    /// Session working directory.
    pub directory: String,
    /// Captured messages.
    pub messages: Vec<MemoryTranscriptMessage>,
    /// Trigger reason label.
    pub reason: String,
    /// Queue timestamp in Unix milliseconds.
    pub queued_at_ms: i64,
}

/// Per-session experience extraction state.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExperienceExtractionState {
    /// In-progress flag.
    pub in_progress: bool,
    /// Coalesced pending context.
    pub pending_context: Option<PendingContext>,
    /// Trailing run counter (capped by MAX_TRAILING_RUNS).
    pub trailing_run_count: u32,
}

/// Experience frontmatter closed field set.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExperienceFrontmatter {
    pub name: String,
    pub description: String,
    #[serde(rename = "type")]
    pub experience_type: String,
    pub recall_count: u32,
    pub category: String,
    pub nature: String,
    pub tier: String,
    pub quality_score: u32,
    pub keywords: Vec<String>,
    pub problem_patterns: Vec<String>,
    pub related_experiences: Vec<String>,
}

/// Experience extraction product.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExperienceProduct {
    pub name: String,
    pub frontmatter: ExperienceFrontmatter,
    pub sections: Vec<String>,
    pub entrypoint_pointer: String,
}
