//! memory-global Cordis service slot.

use cordis_rs::Service;

use crate::memory::common::error::MemoryError;
use crate::memory::common::types::MemoryFileInfo;
use crate::memory::memory_global::api::MemoryGlobalApi;

/// Cordis slot `codeagent.memory.global`.
pub struct MemoryGlobalService {
    /// Active implementation.
    pub api: Box<dyn MemoryGlobalApi>,
}

impl MemoryGlobalService {
    /// Wrap an implementation.
    pub fn new(api: Box<dyn MemoryGlobalApi>) -> Self {
        Self { api }
    }
    /// List global memories.
    pub fn list_global_memories(
        &self,
        workspace_id: Option<&str>,
    ) -> Result<Vec<MemoryFileInfo>, MemoryError> {
        self.api.list_global_memories(workspace_id)
    }
    /// Read one global memory.
    pub fn get_global_memory(
        &self,
        workspace_id: Option<&str>,
        filename: &str,
    ) -> Result<MemoryFileInfo, MemoryError> {
        self.api.get_global_memory(workspace_id, filename)
    }
    /// Build the agentsMd section.
    pub fn build_agents_md_section(&self, workspace_id: Option<&str>) -> String {
        self.api.build_agents_md_section(workspace_id)
    }
    /// Managed path protection.
    pub fn is_managed_memory_path(&self, path: &str) -> bool {
        self.api.is_managed_memory_path(path)
    }
}

impl Service for MemoryGlobalService {
    const NAME: &'static str = "codeagent.memory.global";
}
