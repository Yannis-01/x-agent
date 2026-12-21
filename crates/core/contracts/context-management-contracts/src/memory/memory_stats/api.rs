//! memory-stats business traits.

use std::collections::HashSet;

use crate::memory::common::error::MemoryError;
use crate::memory::memory_stats::types::{DegradeReason, MemoryStats, RecallShape};

/// Public statistics API.
pub trait MemoryStatsApi: Send + Sync {
    /// Apply negative feedback degradation and persist immediately.
    fn degrade_memory_stat(
        &self,
        memory_dir: &str,
        filename: &str,
        reason: DegradeReason,
    ) -> Result<(), MemoryError>;
    /// Read per-file statistics.
    fn read_memory_stats(&self, memory_dir: &str) -> Result<MemoryStats, MemoryError>;
    /// Remove a file's statistics.
    fn remove_memory_stat(&self, memory_dir: &str, filename: &str) -> Result<(), MemoryError>;
    /// Remove orphan statistics not present in `existing_filenames`.
    fn cleanup_orphaned_stats(
        &self,
        memory_dir: &str,
        existing_filenames: &HashSet<String>,
    ) -> Result<usize, MemoryError>;
    /// Merge archived statistics back into main entries.
    fn merge_archived_stats(&self, memory_dir: &str) -> Result<usize, MemoryError>;
    /// Flush all buffered recall counts.
    fn flush_all_buffers(&self) -> Result<(), MemoryError>;
    /// Compute recall-shape telemetry for a directory.
    fn log_memory_recall_shape(&self, memory_dir: &str) -> RecallShape;
}
