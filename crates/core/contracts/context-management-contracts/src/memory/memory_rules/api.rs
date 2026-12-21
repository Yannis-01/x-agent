//! memory-rules business traits.

use crate::memory::common::error::MemoryError;
use crate::memory::common::types::{MemoryFileInfo, MemoryLayer};

/// Rules memory API.
pub trait MemoryRulesApi: Send + Sync {
    /// List rule memory files.
    fn list_rule_memories(&self, directory: &str) -> Result<Vec<MemoryFileInfo>, MemoryError>;
    /// Read one rule memory file.
    fn get_rule_memory(
        &self,
        directory: &str,
        filename: &str,
    ) -> Result<MemoryFileInfo, MemoryError>;
    /// Match conditional rules against current context paths.
    fn match_conditional_rules(
        &self,
        directory: &str,
        context_paths: &[String],
    ) -> Result<Vec<MemoryFileInfo>, MemoryError>;
    /// Resolve effective memory layer of a rule file.
    fn effective_rule_layer(&self, directory: &str, filename: &str) -> Option<MemoryLayer>;
}
