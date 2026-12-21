//! memory-stats Cordis service slot.

use std::collections::HashSet;

use cordis_rs::Service;

use crate::memory::common::error::MemoryError;
use crate::memory::memory_stats::api::MemoryStatsApi;
use crate::memory::memory_stats::types::{DegradeReason, MemoryStats, RecallShape};

/// Cordis slot `codeagent.memory.stats`.
pub struct MemoryStatsService {
    /// Active statistics implementation.
    pub api: Box<dyn MemoryStatsApi>,
}

impl MemoryStatsService {
    /// Wrap a statistics implementation.
    pub fn new(api: Box<dyn MemoryStatsApi>) -> Self {
        Self { api }
    }

    /// Apply negative feedback degradation.
    pub fn degrade_memory_stat(
        &self,
        memory_dir: &str,
        filename: &str,
        reason: DegradeReason,
    ) -> Result<(), MemoryError> {
        self.api.degrade_memory_stat(memory_dir, filename, reason)
    }

    /// Read per-file statistics.
    pub fn read_memory_stats(&self, memory_dir: &str) -> Result<MemoryStats, MemoryError> {
        self.api.read_memory_stats(memory_dir)
    }

    /// Remove a file's statistics.
    pub fn remove_memory_stat(&self, memory_dir: &str, filename: &str) -> Result<(), MemoryError> {
        self.api.remove_memory_stat(memory_dir, filename)
    }

    /// Remove orphan statistics not present in `existing_filenames`.
    pub fn cleanup_orphaned_stats(
        &self,
        memory_dir: &str,
        existing_filenames: &HashSet<String>,
    ) -> Result<usize, MemoryError> {
        self.api
            .cleanup_orphaned_stats(memory_dir, existing_filenames)
    }

    /// Merge archived statistics back into main entries.
    pub fn merge_archived_stats(&self, memory_dir: &str) -> Result<usize, MemoryError> {
        self.api.merge_archived_stats(memory_dir)
    }

    /// Flush all buffered counts.
    pub fn flush_all_buffers(&self) -> Result<(), MemoryError> {
        self.api.flush_all_buffers()
    }

    /// Compute recall-shape telemetry for a directory.
    pub fn log_memory_recall_shape(&self, memory_dir: &str) -> RecallShape {
        self.api.log_memory_recall_shape(memory_dir)
    }
}

impl Service for MemoryStatsService {
    const NAME: &'static str = "codeagent.memory.stats";
}
