//! memory-eliminate eviction configuration, decisions and results.

use serde::{Deserialize, Serialize};

use crate::memory::common::constants::{
    DEFAULT_MAX_AGE_DAYS, DEFAULT_MAX_FILES, DEFAULT_MIN_RECALL_COUNT, DEFAULT_PROTECTION_DAYS,
};

/// Memory eviction configuration (`autoMemoryEviction`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct EvictionConfig {
    /// Tier 1 max age in days.
    pub max_age_days: i32,
    /// Tier 1 low recall threshold.
    pub min_recall_count: i32,
    /// Protection window in days (never evict younger files).
    pub protection_days: i32,
    /// Automatic eviction trigger threshold.
    pub max_files: i32,
}

impl Default for EvictionConfig {
    fn default() -> Self {
        Self {
            max_age_days: DEFAULT_MAX_AGE_DAYS,
            min_recall_count: DEFAULT_MIN_RECALL_COUNT,
            protection_days: DEFAULT_PROTECTION_DAYS,
            max_files: DEFAULT_MAX_FILES,
        }
    }
}

impl EvictionConfig {
    /// Validate ranges and fall back to defaults for invalid fields.
    pub fn sanitized(self) -> Self {
        let default = Self::default();
        Self {
            max_age_days: if self.max_age_days > 0_i32 {
                self.max_age_days
            } else {
                default.max_age_days
            },
            min_recall_count: if self.min_recall_count >= 0_i32 {
                self.min_recall_count
            } else {
                default.min_recall_count
            },
            protection_days: if self.protection_days > 0_i32 {
                self.protection_days
            } else {
                default.protection_days
            },
            max_files: if self.max_files > 0_i32 {
                self.max_files
            } else {
                default.max_files
            },
        }
    }
}

/// Eviction operation result for one directory.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct EvictionResult {
    /// Number of evicted files.
    pub evicted_count: u32,
    /// Relative filenames of evicted files.
    pub evicted_files: Vec<String>,
    /// Per-file failures.
    pub errors: Vec<String>,
}

/// Synchronous pre-extraction limit result.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnforceLimitResult {
    /// Number of evicted files.
    pub evicted_count: u32,
    /// Tier numbers (1/2/3) that evicted at least one file.
    pub tiers_used: Vec<u8>,
}

/// Aggregate eviction decision counts for telemetry.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct EvictionStats {
    /// Files scanned.
    pub scanned_count: u32,
    /// Candidate count across decision passes.
    pub candidate_count: u32,
    /// Evicted count.
    pub evicted_count: u32,
    /// Delete failures.
    pub delete_failed_count: u32,
    /// Files protected by the protection window.
    pub protected_count: u32,
    /// Files skipped because recall count was high.
    pub high_recall_count: u32,
    /// Files skipped because they were too young.
    pub young_count: u32,
}

/// Single-file eviction decision.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EvictDecision {
    /// Whether to evict.
    pub should_evict: bool,
    /// Eviction tier when eligible.
    pub tier: Option<u8>,
    /// Stable reason label.
    pub reason: String,
}
