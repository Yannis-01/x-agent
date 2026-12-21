//! memory-index Cordis service slot and registration helper.

use std::sync::Arc;

use cordis_rs::Service;

use crate::memory::common::error::MemoryError;
use crate::memory::memory_index::api::{MemoryIndex, MemoryIndexApi};
use crate::memory::memory_index::types::{FindRelevantMemoriesOptions, RelevantMemory};

/// Cordis slot `codeagent.memory.index`.
pub struct MemoryIndexService {
    /// Active registry implementation.
    pub api: Box<dyn MemoryIndexApi>,
}

impl MemoryIndexService {
    /// Wrap a registry implementation.
    pub fn new(api: Box<dyn MemoryIndexApi>) -> Self {
        Self { api }
    }

    /// Register the active index implementation.
    pub fn register_index(&self, index: Arc<dyn MemoryIndex>) -> Result<(), MemoryError> {
        self.api.register_index(index)
    }

    /// Remove the active index implementation when it matches `index`.
    pub fn unregister_index(&self, index: &Arc<dyn MemoryIndex>) -> Result<(), MemoryError> {
        self.api.unregister_index(index)
    }

    /// Dispatch a relevant-memory query.
    pub fn find_relevant(
        &self,
        query: &str,
        memory_dir: &str,
        opts: &FindRelevantMemoriesOptions,
    ) -> Result<Vec<RelevantMemory>, MemoryError> {
        self.api.find_relevant(query, memory_dir, opts)
    }
}

impl Service for MemoryIndexService {
    const NAME: &'static str = "codeagent.memory.index";
}

/// Register an implementation through the contract service.
pub fn register_index(
    service: &MemoryIndexService,
    index: Arc<dyn MemoryIndex>,
) -> Result<(), MemoryError> {
    service.register_index(index)
}
