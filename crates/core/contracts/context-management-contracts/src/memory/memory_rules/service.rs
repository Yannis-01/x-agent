//! memory-rules Cordis service slot.

use cordis_rs::Service;

use crate::memory::common::error::MemoryError;
use crate::memory::common::types::{MemoryFileInfo, MemoryLayer};
use crate::memory::memory_rules::api::MemoryRulesApi;

/// Cordis slot `codeagent.memory.rules`.
pub struct MemoryRulesService {
    /// Active implementation.
    pub api: Box<dyn MemoryRulesApi>,
}

impl MemoryRulesService {
    /// Wrap an implementation.
    pub fn new(api: Box<dyn MemoryRulesApi>) -> Self {
        Self { api }
    }
    /// List rule memories.
    pub fn list_rule_memories(&self, directory: &str) -> Result<Vec<MemoryFileInfo>, MemoryError> {
        self.api.list_rule_memories(directory)
    }
    /// Read one rule memory.
    pub fn get_rule_memory(
        &self,
        directory: &str,
        filename: &str,
    ) -> Result<MemoryFileInfo, MemoryError> {
        self.api.get_rule_memory(directory, filename)
    }
    /// Match conditional rules.
    pub fn match_conditional_rules(
        &self,
        directory: &str,
        context_paths: &[String],
    ) -> Result<Vec<MemoryFileInfo>, MemoryError> {
        self.api.match_conditional_rules(directory, context_paths)
    }
    /// Effective rule layer.
    pub fn effective_rule_layer(&self, directory: &str, filename: &str) -> Option<MemoryLayer> {
        self.api.effective_rule_layer(directory, filename)
    }
}

impl Service for MemoryRulesService {
    const NAME: &'static str = "codeagent.memory.rules";
}
