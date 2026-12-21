//! memory-agents business traits.

use crate::memory::common::error::MemoryError;
use crate::memory::common::types::MemoryFileInfo;
use crate::memory::memory_agents::types::{
    AgentMemoryScope, CustomAgentDefinition, SnapshotCheckResult,
};
use crate::memory::memory_workspace::types::MemoryFilesResult;

/// Agent memory API.
pub trait MemoryAgentsApi: Send + Sync {
    /// Resolve agent memory directory for a scope.
    fn get_agent_memory_dir(
        &self,
        agent_type: &str,
        scope: AgentMemoryScope,
        directory: &str,
    ) -> Result<String, MemoryError>;
    /// Resolve agent memory entrypoint (`MEMORY.md`).
    fn get_agent_memory_entrypoint(
        &self,
        agent_type: &str,
        scope: AgentMemoryScope,
        directory: &str,
    ) -> Result<String, MemoryError>;
    /// Whether a path belongs to an agent memory directory.
    fn is_agent_memory_path(&self, absolute_path: &str, directory: &str) -> bool;
    /// Load agent memory prompt for one scope.
    fn load_agent_memory_prompt(
        &self,
        agent_type: &str,
        scope: AgentMemoryScope,
        directory: &str,
    ) -> Result<String, MemoryError>;
    /// Human-readable scope display name.
    fn get_memory_scope_display(&self, memory: Option<AgentMemoryScope>) -> String;
    /// List agent memory files.
    fn list_agent_memories(
        &self,
        agent_type: &str,
        scope: AgentMemoryScope,
        directory: &str,
        limit: Option<u32>,
        offset: Option<u32>,
    ) -> Result<MemoryFilesResult, MemoryError>;
    /// Read one agent memory file.
    fn get_agent_memory(
        &self,
        agent_type: &str,
        scope: AgentMemoryScope,
        directory: &str,
        filename: &str,
    ) -> Result<MemoryFileInfo, MemoryError>;
    /// Delete one agent memory file.
    fn delete_agent_memory(
        &self,
        agent_type: &str,
        scope: AgentMemoryScope,
        directory: &str,
        filename: &str,
    ) -> Result<(), MemoryError>;
    /// Inject Write/Edit/Read into a declared tool list.
    fn inject_memory_tools(
        &self,
        tools: Option<Vec<String>>,
        memory: Option<AgentMemoryScope>,
    ) -> Result<Option<Vec<String>>, MemoryError>;
    /// Resolve a system prompt with memory appended when enabled.
    fn build_system_prompt(
        &self,
        base_prompt: &str,
        agent_type: &str,
        memory: Option<AgentMemoryScope>,
        directory: &str,
    ) -> Result<String, MemoryError>;
    /// Snapshot directory for an agent.
    fn get_snapshot_dir_for_agent(
        &self,
        agent_type: &str,
        directory: &str,
    ) -> Result<String, MemoryError>;
    /// Check user-scope snapshot state.
    fn check_agent_memory_snapshot(
        &self,
        agent_type: &str,
        scope: AgentMemoryScope,
        directory: &str,
    ) -> Result<SnapshotCheckResult, MemoryError>;
    /// Initialize local memory from project snapshot.
    fn initialize_from_snapshot(
        &self,
        agent_type: &str,
        scope: AgentMemoryScope,
        directory: &str,
        snapshot_timestamp: &str,
    ) -> Result<(), MemoryError>;
    /// Check/initialize snapshots for custom agent definitions.
    fn initialize_agent_memory_snapshots(
        &self,
        agents: Vec<CustomAgentDefinition>,
        directory: &str,
    ) -> Result<Vec<CustomAgentDefinition>, MemoryError>;
    /// Whether auto memory is enabled.
    fn is_auto_memory_enabled(&self) -> bool;
}
