//! memory-index business traits.

use std::sync::Arc;

use crate::memory::common::error::MemoryError;
use crate::memory::memory_index::types::{FindRelevantMemoriesOptions, RelevantMemory};

/// Contract for a searchable memory index implementation.
pub trait MemoryIndex: Send + Sync {
    /// Find up to five relevant memories for a query.
    fn find_relevant(
        &self,
        query: &str,
        memory_dir: &str,
        opts: &FindRelevantMemoriesOptions,
    ) -> Result<Vec<RelevantMemory>, MemoryError>;
}

/// Registry API exposed by the `memory-index` contract service.
pub trait MemoryIndexApi: Send + Sync {
    /// Register the active index implementation.
    fn register_index(&self, index: Arc<dyn MemoryIndex>) -> Result<(), MemoryError>;
    /// Remove the active index implementation when it matches `index`.
    fn unregister_index(&self, index: &Arc<dyn MemoryIndex>) -> Result<(), MemoryError>;
    /// Dispatch a query to the active implementation, or return empty when absent.
    fn find_relevant(
        &self,
        query: &str,
        memory_dir: &str,
        opts: &FindRelevantMemoriesOptions,
    ) -> Result<Vec<RelevantMemory>, MemoryError>;
}
