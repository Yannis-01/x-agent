//! memory-stats statistics, degradation reason and recall-shape types.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};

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
