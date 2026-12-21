//! Phase 2 memory service slots and domain traits.

use cordis_rs::Service;

use super::{
    AgentMemoryScope, CustomAgentDefinition, ExperienceFile, ExperienceIndex, ExperienceListResult,
    ExperienceRetrieveOptions, FeedbackResult, LexicalIndex, MemoryError, MemoryFileInfo,
    MemoryFilesResult, MemoryLayer, MigrationReport, RetrievalResult, SnapshotCheckResult,
};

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

/// Experience memory API.
pub trait MemoryExperienceApi: Send + Sync {
    /// Retrieve relevant experiences using V1/V2 dispatch.
    fn retrieve_experiences(
        &self,
        query: &str,
        memory_dir: &str,
        options: Option<ExperienceRetrieveOptions>,
    ) -> Result<RetrievalResult, MemoryError>;
    /// Render retrieval result as injection text and emit inject event.
    fn inject_experiences(
        &self,
        result: &RetrievalResult,
        memory_dir: &str,
    ) -> Result<String, MemoryError>;
    /// Detect feedback in a user message.
    fn detect_feedback(&self, message: &str) -> Result<Option<FeedbackResult>, MemoryError>;
    /// Apply feedback to index and stats.
    fn apply_feedback(
        &self,
        memory_dir: &str,
        hit_paths: Vec<String>,
        result: FeedbackResult,
    ) -> Result<FeedbackResult, MemoryError>;
    /// Last hit paths.
    fn get_last_experience_hit_paths(&self) -> Result<Vec<String>, MemoryError>;
    /// Set last hit paths.
    fn set_last_experience_hit_paths(&self, paths: Vec<String>) -> Result<(), MemoryError>;
    /// Read experience index.
    fn read_experience_index(&self, memory_dir: &str) -> Result<ExperienceIndex, MemoryError>;
    /// Read lexical index.
    fn read_lexical_index(&self, memory_dir: &str) -> Result<LexicalIndex, MemoryError>;
    /// Full V2 rebuild.
    fn rebuild_index(&self, memory_dir: &str) -> Result<(), MemoryError>;
    /// Legacy rebuild.
    fn rebuild_experience_index(&self, memory_dir: &str) -> Result<(), MemoryError>;
    /// V2 flag.
    fn is_memory_recall_v2_enabled(&self) -> bool;
    /// List experiences.
    fn list_experiences(
        &self,
        memory_dir: &str,
        limit: Option<u32>,
        offset: Option<u32>,
    ) -> Result<ExperienceListResult, MemoryError>;
    /// Read one experience.
    fn get_experience(
        &self,
        memory_dir: &str,
        filename: &str,
    ) -> Result<ExperienceFile, MemoryError>;
    /// Delete one experience.
    fn delete_experience(&self, memory_dir: &str, filename: &str) -> Result<(), MemoryError>;
}

/// Cordis slot `codeagent.memory.experience`.
pub struct MemoryExperienceService {
    /// Active implementation.
    pub api: Box<dyn MemoryExperienceApi>,
}

impl MemoryExperienceService {
    /// Wrap an implementation.
    pub fn new(api: Box<dyn MemoryExperienceApi>) -> Self {
        Self { api }
    }
    /// Retrieve experiences.
    pub fn retrieve_experiences(
        &self,
        query: &str,
        memory_dir: &str,
        options: Option<ExperienceRetrieveOptions>,
    ) -> Result<RetrievalResult, MemoryError> {
        self.api.retrieve_experiences(query, memory_dir, options)
    }
    /// Inject experiences.
    pub fn inject_experiences(
        &self,
        result: &RetrievalResult,
        memory_dir: &str,
    ) -> Result<String, MemoryError> {
        self.api.inject_experiences(result, memory_dir)
    }
    /// Detect feedback.
    pub fn detect_feedback(&self, message: &str) -> Result<Option<FeedbackResult>, MemoryError> {
        self.api.detect_feedback(message)
    }
    /// Apply feedback.
    pub fn apply_feedback(
        &self,
        memory_dir: &str,
        hit_paths: Vec<String>,
        result: FeedbackResult,
    ) -> Result<FeedbackResult, MemoryError> {
        self.api.apply_feedback(memory_dir, hit_paths, result)
    }
    /// Get last hit paths.
    pub fn get_last_experience_hit_paths(&self) -> Result<Vec<String>, MemoryError> {
        self.api.get_last_experience_hit_paths()
    }
    /// Set last hit paths.
    pub fn set_last_experience_hit_paths(&self, paths: Vec<String>) -> Result<(), MemoryError> {
        self.api.set_last_experience_hit_paths(paths)
    }
    /// Read index.
    pub fn read_experience_index(&self, memory_dir: &str) -> Result<ExperienceIndex, MemoryError> {
        self.api.read_experience_index(memory_dir)
    }
    /// Read lexical index.
    pub fn read_lexical_index(&self, memory_dir: &str) -> Result<LexicalIndex, MemoryError> {
        self.api.read_lexical_index(memory_dir)
    }
    /// Rebuild V2 index.
    pub fn rebuild_index(&self, memory_dir: &str) -> Result<(), MemoryError> {
        self.api.rebuild_index(memory_dir)
    }
    /// Rebuild legacy index.
    pub fn rebuild_experience_index(&self, memory_dir: &str) -> Result<(), MemoryError> {
        self.api.rebuild_experience_index(memory_dir)
    }
    /// V2 flag.
    pub fn is_memory_recall_v2_enabled(&self) -> bool {
        self.api.is_memory_recall_v2_enabled()
    }
    /// List experiences.
    pub fn list_experiences(
        &self,
        memory_dir: &str,
        limit: Option<u32>,
        offset: Option<u32>,
    ) -> Result<ExperienceListResult, MemoryError> {
        self.api.list_experiences(memory_dir, limit, offset)
    }
    /// Get experience.
    pub fn get_experience(
        &self,
        memory_dir: &str,
        filename: &str,
    ) -> Result<ExperienceFile, MemoryError> {
        self.api.get_experience(memory_dir, filename)
    }
    /// Delete experience.
    pub fn delete_experience(&self, memory_dir: &str, filename: &str) -> Result<(), MemoryError> {
        self.api.delete_experience(memory_dir, filename)
    }
}

impl Service for MemoryExperienceService {
    const NAME: &'static str = "codeagent.memory.experience";
}

/// Migration API.
pub trait MemoryMigrationApi: Send + Sync {
    /// Migrate ContextFS memories to legacy files.
    fn migrate_contextfs_to_legacy(
        &self,
        memory_dir: &str,
        dry_run: bool,
    ) -> Result<MigrationReport, MemoryError>;
    /// Preview migration without writes.
    fn dry_run_contextfs_to_legacy(&self, memory_dir: &str)
    -> Result<MigrationReport, MemoryError>;
    /// Whether the memory directory is already migrated.
    fn is_migrated(&self, memory_dir: &str) -> bool;
}

/// Cordis slot `codeagent.memory.migration`.
pub struct MemoryMigrationService {
    /// Active implementation.
    pub api: Box<dyn MemoryMigrationApi>,
}

impl MemoryMigrationService {
    /// Wrap an implementation.
    pub fn new(api: Box<dyn MemoryMigrationApi>) -> Self {
        Self { api }
    }
    /// Migrate.
    pub fn migrate_contextfs_to_legacy(
        &self,
        memory_dir: &str,
        dry_run: bool,
    ) -> Result<MigrationReport, MemoryError> {
        self.api.migrate_contextfs_to_legacy(memory_dir, dry_run)
    }
    /// Dry run.
    pub fn dry_run_contextfs_to_legacy(
        &self,
        memory_dir: &str,
    ) -> Result<MigrationReport, MemoryError> {
        self.api.dry_run_contextfs_to_legacy(memory_dir)
    }
    /// Whether migrated.
    pub fn is_migrated(&self, memory_dir: &str) -> bool {
        self.api.is_migrated(memory_dir)
    }
}

impl Service for MemoryMigrationService {
    const NAME: &'static str = "codeagent.memory.migration";
}
