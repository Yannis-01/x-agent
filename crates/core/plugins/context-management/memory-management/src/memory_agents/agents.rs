//! Agent memory service implementation.

use std::{fs, sync::Arc};

use context_management_contracts::memory::{
    AgentMemoryScope, CustomAgentDefinition, IoError, MemoryAgentsApi, MemoryDeletePayload,
    MemoryError, MemoryFileInfo, MemoryFilesResult, SnapshotCheckResult,
};

use crate::memory_agents::{config::MemoryAgentsConfig, path, prompt, snapshot};

/// Event emitter port for agent memory.
pub trait MemoryAgentsEventEmitter: Send + Sync {
    /// Emit `memory-management/memory.delete`.
    fn emit_delete(&self, payload: MemoryDeletePayload);
}

/// No-op event emitter.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoopMemoryAgentsEventEmitter;

impl MemoryAgentsEventEmitter for NoopMemoryAgentsEventEmitter {
    fn emit_delete(&self, _: MemoryDeletePayload) {}
}

/// Agent memory service.
#[derive(Clone)]
pub struct MemoryAgents {
    config: MemoryAgentsConfig,
    events: Arc<dyn MemoryAgentsEventEmitter>,
}

impl MemoryAgents {
    /// Create a service with configuration.
    pub fn new(config: MemoryAgentsConfig) -> Self {
        Self {
            config,
            events: Arc::new(NoopMemoryAgentsEventEmitter),
        }
    }

    /// Attach an event emitter.
    pub fn with_event_emitter(mut self, events: Arc<dyn MemoryAgentsEventEmitter>) -> Self {
        self.events = events;
        self
    }

    /// Current configuration.
    pub fn config(&self) -> &MemoryAgentsConfig {
        &self.config
    }

    /// Resolve agent memory directory.
    pub fn get_agent_memory_dir(
        &self,
        agent_type: &str,
        scope: AgentMemoryScope,
        directory: &str,
    ) -> Result<String, MemoryError> {
        Ok(
            path::resolve_memory_dir(&self.config, agent_type, scope, directory)?
                .to_string_lossy()
                .into_owned(),
        )
    }

    /// Resolve entrypoint path.
    pub fn get_agent_memory_entrypoint(
        &self,
        agent_type: &str,
        scope: AgentMemoryScope,
        directory: &str,
    ) -> Result<String, MemoryError> {
        let dir = path::resolve_memory_dir(&self.config, agent_type, scope, directory)?;
        Ok(dir.join("MEMORY.md").to_string_lossy().into_owned())
    }

    /// Path ownership check.
    pub fn is_agent_memory_path(&self, absolute_path: &str, directory: &str) -> bool {
        path::is_agent_memory_path(&self.config, absolute_path, directory)
    }

    /// Load agent memory prompt for a scope.
    pub fn load_agent_memory_prompt(
        &self,
        agent_type: &str,
        scope: AgentMemoryScope,
        directory: &str,
    ) -> Result<String, MemoryError> {
        let dir = path::resolve_memory_dir(&self.config, agent_type, scope, directory)?;
        // AR-AGM-L01: build the prompt first in the sync callback, then run
        // directory creation and dangling-index cleanup fire-and-forget.
        let text = prompt::build_agent_prompt(&dir, prompt::scope_note(scope));
        prompt::spawn_background_maintenance(dir);
        Ok(text)
    }

    /// Human readable scope display name.
    pub fn get_memory_scope_display(&self, memory: Option<AgentMemoryScope>) -> String {
        match memory {
            Some(AgentMemoryScope::User) => "User (cross-project)".to_owned(),
            Some(AgentMemoryScope::Project) => "Project (team-shared)".to_owned(),
            Some(AgentMemoryScope::Local) => "Local (machine-specific)".to_owned(),
            None => "Unknown".to_owned(),
        }
    }

    /// List agent memory files.
    pub fn list_agent_memories(
        &self,
        agent_type: &str,
        scope: AgentMemoryScope,
        directory: &str,
        limit: Option<u32>,
        offset: Option<u32>,
    ) -> Result<MemoryFilesResult, MemoryError> {
        let dir = path::resolve_memory_dir(&self.config, agent_type, scope, directory)?;
        prompt::list_memory_files(&dir, limit, offset)
    }

    /// Read one agent memory file.
    pub fn get_agent_memory(
        &self,
        agent_type: &str,
        scope: AgentMemoryScope,
        directory: &str,
        filename: &str,
    ) -> Result<MemoryFileInfo, MemoryError> {
        let dir = path::resolve_memory_dir(&self.config, agent_type, scope, directory)?;
        let candidate = prompt::resolve_child(&dir, filename)?;
        prompt::read_memory_file(&candidate)
    }

    /// Delete one agent memory file (only project and user scopes).
    pub fn delete_agent_memory(
        &self,
        agent_type: &str,
        scope: AgentMemoryScope,
        directory: &str,
        filename: &str,
    ) -> Result<(), MemoryError> {
        if scope == AgentMemoryScope::Local || self.config.is_remote() {
            return Err(MemoryError::PathForbidden(
                "agent memory scope cannot be deleted".into(),
            ));
        }
        let dir = path::resolve_memory_dir(&self.config, agent_type, scope, directory)?;
        let candidate = prompt::resolve_child(&dir, filename)?;
        if !candidate.is_file() {
            return Err(MemoryError::Io(IoError {
                kind: "notfound".into(),
                message: "agent memory file not found".into(),
            }));
        }
        fs::remove_file(&candidate)?;
        let memory_dir = dir.to_string_lossy().into_owned();
        let relative = prompt::relative_name(&dir, &candidate);
        self.events.emit_delete(MemoryDeletePayload {
            memory_dir,
            filename: relative,
            reason: "delete".into(),
        });
        Ok(())
    }

    /// Inject Write/Edit/Read into a declared tool list.
    pub fn inject_memory_tools(
        &self,
        tools: Option<Vec<String>>,
        memory: Option<AgentMemoryScope>,
    ) -> Result<Option<Vec<String>>, MemoryError> {
        if !self.config.auto_memory_enabled() || memory.is_none() {
            return Ok(tools);
        }
        let Some(mut tools) = tools else {
            return Ok(None);
        };
        for required in ["Write", "Edit", "Read"] {
            if !tools.iter().any(|tool| tool == required) {
                tools.push(required.to_owned());
            }
        }
        Ok(Some(tools))
    }

    /// Build system prompt with memory appended when enabled.
    pub fn build_system_prompt(
        &self,
        base_prompt: &str,
        agent_type: &str,
        memory: Option<AgentMemoryScope>,
        directory: &str,
    ) -> Result<String, MemoryError> {
        if !self.config.auto_memory_enabled() {
            return Ok(base_prompt.to_owned());
        }
        let Some(scope) = memory else {
            return Ok(base_prompt.to_owned());
        };
        let memory_prompt = self.load_agent_memory_prompt(agent_type, scope, directory)?;
        Ok(format!("{base_prompt}\n\n{memory_prompt}"))
    }

    /// Create a lazy system-prompt getter closure.
    pub fn system_prompt_getter(
        &self,
        base_prompt: String,
        agent_type: String,
        memory: Option<AgentMemoryScope>,
        directory: String,
    ) -> Box<dyn Fn() -> Result<String, MemoryError> + Send + Sync> {
        create_system_prompt_getter(self.clone(), base_prompt, agent_type, memory, directory)
    }

    /// Snapshot directory for an agent.
    pub fn get_snapshot_dir_for_agent(
        &self,
        agent_type: &str,
        directory: &str,
    ) -> Result<String, MemoryError> {
        Ok(snapshot::snapshot_dir_for_agent(agent_type, directory)?
            .to_string_lossy()
            .into_owned())
    }

    /// Check snapshot state.
    pub fn check_agent_memory_snapshot(
        &self,
        agent_type: &str,
        scope: AgentMemoryScope,
        directory: &str,
    ) -> Result<SnapshotCheckResult, MemoryError> {
        snapshot::check_agent_memory_snapshot(&self.config, agent_type, scope, directory)
    }

    /// Initialize from snapshot.
    pub fn initialize_from_snapshot(
        &self,
        agent_type: &str,
        scope: AgentMemoryScope,
        directory: &str,
        snapshot_timestamp: &str,
    ) -> Result<(), MemoryError> {
        snapshot::initialize_from_snapshot(
            &self.config,
            agent_type,
            scope,
            directory,
            snapshot_timestamp,
        )
    }

    /// Batch snapshot initialization for custom agent definitions.
    pub fn initialize_agent_memory_snapshots(
        &self,
        agents: Vec<CustomAgentDefinition>,
        directory: &str,
    ) -> Result<Vec<CustomAgentDefinition>, MemoryError> {
        snapshot::initialized_agent_memory_snapshots(&self.config, &agents, directory)
    }

    /// Auto memory switch.
    pub fn is_auto_memory_enabled(&self) -> bool {
        self.config.auto_memory_enabled()
    }

    /// Delete whitelist predicate.
    pub fn is_deletable_agent_memory_scope(&self, scope: AgentMemoryScope) -> bool {
        !matches!(scope, AgentMemoryScope::Local) && !self.config.is_remote()
    }
}

/// Free function creating a lazy system-prompt getter.
pub fn create_system_prompt_getter(
    agents: MemoryAgents,
    base_prompt: String,
    agent_type: String,
    memory: Option<AgentMemoryScope>,
    directory: String,
) -> Box<dyn Fn() -> Result<String, MemoryError> + Send + Sync> {
    Box::new(move || agents.build_system_prompt(&base_prompt, &agent_type, memory, &directory))
}

impl MemoryAgentsApi for MemoryAgents {
    fn get_agent_memory_dir(
        &self,
        agent_type: &str,
        scope: AgentMemoryScope,
        directory: &str,
    ) -> Result<String, MemoryError> {
        self.get_agent_memory_dir(agent_type, scope, directory)
    }
    fn get_agent_memory_entrypoint(
        &self,
        agent_type: &str,
        scope: AgentMemoryScope,
        directory: &str,
    ) -> Result<String, MemoryError> {
        self.get_agent_memory_entrypoint(agent_type, scope, directory)
    }
    fn is_agent_memory_path(&self, absolute_path: &str, directory: &str) -> bool {
        self.is_agent_memory_path(absolute_path, directory)
    }
    fn load_agent_memory_prompt(
        &self,
        agent_type: &str,
        scope: AgentMemoryScope,
        directory: &str,
    ) -> Result<String, MemoryError> {
        self.load_agent_memory_prompt(agent_type, scope, directory)
    }
    fn get_memory_scope_display(&self, memory: Option<AgentMemoryScope>) -> String {
        self.get_memory_scope_display(memory)
    }
    fn list_agent_memories(
        &self,
        agent_type: &str,
        scope: AgentMemoryScope,
        directory: &str,
        limit: Option<u32>,
        offset: Option<u32>,
    ) -> Result<MemoryFilesResult, MemoryError> {
        self.list_agent_memories(agent_type, scope, directory, limit, offset)
    }
    fn get_agent_memory(
        &self,
        agent_type: &str,
        scope: AgentMemoryScope,
        directory: &str,
        filename: &str,
    ) -> Result<MemoryFileInfo, MemoryError> {
        self.get_agent_memory(agent_type, scope, directory, filename)
    }
    fn delete_agent_memory(
        &self,
        agent_type: &str,
        scope: AgentMemoryScope,
        directory: &str,
        filename: &str,
    ) -> Result<(), MemoryError> {
        self.delete_agent_memory(agent_type, scope, directory, filename)
    }
    fn inject_memory_tools(
        &self,
        tools: Option<Vec<String>>,
        memory: Option<AgentMemoryScope>,
    ) -> Result<Option<Vec<String>>, MemoryError> {
        self.inject_memory_tools(tools, memory)
    }
    fn build_system_prompt(
        &self,
        base_prompt: &str,
        agent_type: &str,
        memory: Option<AgentMemoryScope>,
        directory: &str,
    ) -> Result<String, MemoryError> {
        self.build_system_prompt(base_prompt, agent_type, memory, directory)
    }
    fn get_snapshot_dir_for_agent(
        &self,
        agent_type: &str,
        directory: &str,
    ) -> Result<String, MemoryError> {
        self.get_snapshot_dir_for_agent(agent_type, directory)
    }
    fn check_agent_memory_snapshot(
        &self,
        agent_type: &str,
        scope: AgentMemoryScope,
        directory: &str,
    ) -> Result<SnapshotCheckResult, MemoryError> {
        self.check_agent_memory_snapshot(agent_type, scope, directory)
    }
    fn initialize_from_snapshot(
        &self,
        agent_type: &str,
        scope: AgentMemoryScope,
        directory: &str,
        snapshot_timestamp: &str,
    ) -> Result<(), MemoryError> {
        self.initialize_from_snapshot(agent_type, scope, directory, snapshot_timestamp)
    }
    fn initialize_agent_memory_snapshots(
        &self,
        agents: Vec<CustomAgentDefinition>,
        directory: &str,
    ) -> Result<Vec<CustomAgentDefinition>, MemoryError> {
        self.initialize_agent_memory_snapshots(agents, directory)
    }
    fn is_auto_memory_enabled(&self) -> bool {
        self.is_auto_memory_enabled()
    }
}

impl snapshot::AgentMemorySnapshotPort for MemoryAgents {
    fn check_snapshot(
        &self,
        agent_type: &str,
        scope: AgentMemoryScope,
        directory: &str,
    ) -> Result<SnapshotCheckResult, MemoryError> {
        self.check_agent_memory_snapshot(agent_type, scope, directory)
    }
    fn initialize_snapshot(
        &self,
        agent_type: &str,
        scope: AgentMemoryScope,
        directory: &str,
        snapshot_timestamp: &str,
    ) -> Result<(), MemoryError> {
        self.initialize_from_snapshot(agent_type, scope, directory, snapshot_timestamp)
    }
    fn initialize_snapshots(
        &self,
        agents: Vec<CustomAgentDefinition>,
        directory: &str,
    ) -> Result<Vec<CustomAgentDefinition>, MemoryError> {
        self.initialize_agent_memory_snapshots(agents, directory)
    }
}

/// Render the generic agent memory prompt section.
pub(crate) fn agent_memory_section_text(agents: &MemoryAgents) -> String {
    if !agents.is_auto_memory_enabled() {
        return String::new();
    }
    "# Agent memory\n\n\
     Agents with a declared memory scope use a persistent memory directory with a MEMORY.md index.\n\
     - user scope: keep learnings general since they apply across all projects\n\
     - project scope: tailor your memories to this project\n\
     - local scope: tailor your memories to this project and machine\n"
        .to_owned()
}
