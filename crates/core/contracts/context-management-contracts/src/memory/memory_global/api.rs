//! memory-global business traits.

use crate::memory::common::error::MemoryError;
use crate::memory::common::types::MemoryFileInfo;

/// Global memory API.
pub trait MemoryGlobalApi: Send + Sync {
    /// List user-level global memories.
    fn list_global_memories(
        &self,
        workspace_id: Option<&str>,
    ) -> Result<Vec<MemoryFileInfo>, MemoryError>;
    /// Read one global memory file.
    fn get_global_memory(
        &self,
        workspace_id: Option<&str>,
        filename: &str,
    ) -> Result<MemoryFileInfo, MemoryError>;
    /// Build the `agentsMd` prompt section.
    fn build_agents_md_section(&self, workspace_id: Option<&str>) -> String;
    /// Whether a path is a Managed protected memory path.
    fn is_managed_memory_path(&self, path: &str) -> bool;
}
