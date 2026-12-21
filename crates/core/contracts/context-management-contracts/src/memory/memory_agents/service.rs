//! memory-agents Cordis service slot.

use cordis_rs::Service;

use crate::memory::common::error::MemoryError;
use crate::memory::common::types::MemoryFileInfo;
use crate::memory::memory_agents::api::MemoryAgentsApi;
use crate::memory::memory_agents::types::{
    AgentMemoryScope, CustomAgentDefinition, SnapshotCheckResult,
};
use crate::memory::memory_workspace::types::MemoryFilesResult;

/// Cordis slot `codeagent.memory.agents`.
pub struct MemoryAgentsService {
    /// Active implementation.
    pub api: Box<dyn MemoryAgentsApi>,
}

impl MemoryAgentsService {
    /// Wrap an implementation.
    pub fn new(api: Box<dyn MemoryAgentsApi>) -> Self {
        Self { api }
    }
    /// Resolve agent memory directory.
    pub fn get_agent_memory_dir(
        &self,
        agent_type: &str,
        scope: AgentMemoryScope,
        directory: &str,
    ) -> Result<String, MemoryError> {
        self.api.get_agent_memory_dir(agent_type, scope, directory)
    }
    /// Resolve entrypoint.
    pub fn get_agent_memory_entrypoint(
        &self,
        agent_type: &str,
        scope: AgentMemoryScope,
        directory: &str,
    ) -> Result<String, MemoryError> {
        self.api
            .get_agent_memory_entrypoint(agent_type, scope, directory)
    }
    /// Path ownership.
    pub fn is_agent_memory_path(&self, absolute_path: &str, directory: &str) -> bool {
        self.api.is_agent_memory_path(absolute_path, directory)
    }
    /// Load prompt.
    pub fn load_agent_memory_prompt(
        &self,
        agent_type: &str,
        scope: AgentMemoryScope,
        directory: &str,
    ) -> Result<String, MemoryError> {
        self.api
            .load_agent_memory_prompt(agent_type, scope, directory)
    }
    /// Scope display.
    pub fn get_memory_scope_display(&self, memory: Option<AgentMemoryScope>) -> String {
        self.api.get_memory_scope_display(memory)
    }
    /// List memories.
    pub fn list_agent_memories(
        &self,
        agent_type: &str,
        scope: AgentMemoryScope,
        directory: &str,
        limit: Option<u32>,
        offset: Option<u32>,
    ) -> Result<MemoryFilesResult, MemoryError> {
        self.api
            .list_agent_memories(agent_type, scope, directory, limit, offset)
    }
    /// Read memory.
    pub fn get_agent_memory(
        &self,
        agent_type: &str,
        scope: AgentMemoryScope,
        directory: &str,
        filename: &str,
    ) -> Result<MemoryFileInfo, MemoryError> {
        self.api
            .get_agent_memory(agent_type, scope, directory, filename)
    }
    /// Delete memory.
    pub fn delete_agent_memory(
        &self,
        agent_type: &str,
        scope: AgentMemoryScope,
        directory: &str,
        filename: &str,
    ) -> Result<(), MemoryError> {
        self.api
            .delete_agent_memory(agent_type, scope, directory, filename)
    }
    /// Tool injection.
    pub fn inject_memory_tools(
        &self,
        tools: Option<Vec<String>>,
        memory: Option<AgentMemoryScope>,
    ) -> Result<Option<Vec<String>>, MemoryError> {
        self.api.inject_memory_tools(tools, memory)
    }
    /// System prompt.
    pub fn build_system_prompt(
        &self,
        base_prompt: &str,
        agent_type: &str,
        memory: Option<AgentMemoryScope>,
        directory: &str,
    ) -> Result<String, MemoryError> {
        self.api
            .build_system_prompt(base_prompt, agent_type, memory, directory)
    }
    /// Snapshot directory.
    pub fn get_snapshot_dir_for_agent(
        &self,
        agent_type: &str,
        directory: &str,
    ) -> Result<String, MemoryError> {
        self.api.get_snapshot_dir_for_agent(agent_type, directory)
    }
    /// Snapshot check.
    pub fn check_agent_memory_snapshot(
        &self,
        agent_type: &str,
        scope: AgentMemoryScope,
        directory: &str,
    ) -> Result<SnapshotCheckResult, MemoryError> {
        self.api
            .check_agent_memory_snapshot(agent_type, scope, directory)
    }
    /// Snapshot init.
    pub fn initialize_from_snapshot(
        &self,
        agent_type: &str,
        scope: AgentMemoryScope,
        directory: &str,
        snapshot_timestamp: &str,
    ) -> Result<(), MemoryError> {
        self.api
            .initialize_from_snapshot(agent_type, scope, directory, snapshot_timestamp)
    }
    /// Batch snapshot init.
    pub fn initialize_agent_memory_snapshots(
        &self,
        agents: Vec<CustomAgentDefinition>,
        directory: &str,
    ) -> Result<Vec<CustomAgentDefinition>, MemoryError> {
        self.api
            .initialize_agent_memory_snapshots(agents, directory)
    }
    /// Auto memory switch.
    pub fn is_auto_memory_enabled(&self) -> bool {
        self.api.is_auto_memory_enabled()
    }
}

impl Service for MemoryAgentsService {
    const NAME: &'static str = "codeagent.memory.agents";
}
