//! Memory phase 3 Cordis service slots and domain traits.

use cordis_rs::Service;
use core_contracts::CancellationToken;

use super::{
    CoveredRange, DreamActivity, DreamGateDecision, EnforceLimitResult, EvictionConfig,
    EvictionResult, ExperienceExtractionState, ExperienceIndex, GateConfigParams, GateInput,
    GateResult, GateSignalsResult, MemoryError, MemoryTranscriptMessage,
};

/// Elimination API.
pub trait MemoryEliminateApi: Send + Sync {
    /// Synchronous pre-extraction memory limit enforcement.
    fn enforce_memory_limit(
        &self,
        memory_dir: &str,
        signal: CancellationToken,
    ) -> Result<EnforceLimitResult, MemoryError>;
    /// Evict memory files under the given or current configuration.
    fn evict_memories(
        &self,
        memory_dir: &str,
        config: Option<EvictionConfig>,
    ) -> Result<EvictionResult, MemoryError>;
    /// Fire-and-forget automatic eviction trigger.
    fn trigger_auto_eviction(&self, memory_dir: &str);
    /// Count memory files in the directory (single pass).
    fn observe_directory(&self, memory_dir: &str) -> Result<u32, MemoryError>;
    /// Current eviction configuration snapshot.
    fn eviction_config(&self) -> EvictionConfig;
    /// Update the cached eviction configuration snapshot.
    fn update_eviction_config(&self, config: EvictionConfig);
}

/// Cordis slot `codeagent.memory.eliminate`.
pub struct MemoryEliminateService {
    pub api: Box<dyn MemoryEliminateApi>,
}

impl MemoryEliminateService {
    pub fn new(api: Box<dyn MemoryEliminateApi>) -> Self {
        Self { api }
    }
    pub fn enforce_memory_limit(
        &self,
        memory_dir: &str,
        signal: CancellationToken,
    ) -> Result<EnforceLimitResult, MemoryError> {
        self.api.enforce_memory_limit(memory_dir, signal)
    }
    pub fn evict_memories(
        &self,
        memory_dir: &str,
        config: Option<EvictionConfig>,
    ) -> Result<EvictionResult, MemoryError> {
        self.api.evict_memories(memory_dir, config)
    }
    pub fn trigger_auto_eviction(&self, memory_dir: &str) {
        self.api.trigger_auto_eviction(memory_dir)
    }
    pub fn observe_directory(&self, memory_dir: &str) -> Result<u32, MemoryError> {
        self.api.observe_directory(memory_dir)
    }
    pub fn eviction_config(&self) -> EvictionConfig {
        self.api.eviction_config()
    }
    pub fn update_eviction_config(&self, config: EvictionConfig) {
        self.api.update_eviction_config(config)
    }
}

impl Service for MemoryEliminateService {
    const NAME: &'static str = "codeagent.memory.eliminate";
}

/// Auto workspace API.
pub trait MemoryAutoWorkspaceApi: Send + Sync {
    /// Six-step gate decision.
    fn evaluate_gate(&self, input: &GateInput) -> GateResult;
    /// Construct eligible delta from raw delta and covered ranges.
    fn construct_eligible_delta(
        &self,
        raw_delta: &[MemoryTranscriptMessage],
        covered: &CoveredRange,
    ) -> Vec<MemoryTranscriptMessage>;
    /// Compute gate signals from messages and context pressure.
    fn compute_gate_signals(
        &self,
        messages: &[MemoryTranscriptMessage],
        context_pressure_ratio: f64,
        config: &GateConfigParams,
    ) -> GateSignalsResult;
    /// Reconcile the session cursor after compaction.
    fn reconcile_memory_cursor(
        &self,
        session_id: &str,
        new_anchor_uuid: Option<&str>,
        remaining_ids: &[String],
    );
    /// Record a covered range for a session.
    fn record_covered_range(&self, session_id: &str, start_uuid: &str, end_uuid: &str);
    /// Get the covered range state for a session.
    fn covered_range(&self, session_id: &str) -> CoveredRange;
    /// Session start memory section injection.
    fn session_start_inject(&self, directory: &str) -> Result<Option<String>, MemoryError>;
    /// Load the 10-section session memory template.
    fn load_session_memory_prompt(&self, home_dir: Option<&str>) -> String;
    /// Build the session memory update prompt.
    fn build_session_memory_update_prompt(&self, current_notes: &str, notes_path: &str) -> String;
    /// Detect an empty session memory template.
    fn is_session_memory_empty(&self, content: &str) -> bool;
    /// Truncate session memory per section for compact.
    fn truncate_session_memory_for_compact(&self, content: &str) -> String;
}

/// Cordis slot `codeagent.memory.auto_workspace`.
pub struct MemoryAutoWorkspaceService {
    pub api: Box<dyn MemoryAutoWorkspaceApi>,
}

impl MemoryAutoWorkspaceService {
    pub fn new(api: Box<dyn MemoryAutoWorkspaceApi>) -> Self {
        Self { api }
    }
    pub fn evaluate_gate(&self, input: &GateInput) -> GateResult {
        self.api.evaluate_gate(input)
    }
    pub fn construct_eligible_delta(
        &self,
        raw_delta: &[MemoryTranscriptMessage],
        covered: &CoveredRange,
    ) -> Vec<MemoryTranscriptMessage> {
        self.api.construct_eligible_delta(raw_delta, covered)
    }
    pub fn compute_gate_signals(
        &self,
        messages: &[MemoryTranscriptMessage],
        context_pressure_ratio: f64,
        config: &GateConfigParams,
    ) -> GateSignalsResult {
        self.api
            .compute_gate_signals(messages, context_pressure_ratio, config)
    }
    pub fn reconcile_memory_cursor(
        &self,
        session_id: &str,
        new_anchor_uuid: Option<&str>,
        remaining_ids: &[String],
    ) {
        self.api
            .reconcile_memory_cursor(session_id, new_anchor_uuid, remaining_ids)
    }
    pub fn record_covered_range(&self, session_id: &str, start_uuid: &str, end_uuid: &str) {
        self.api
            .record_covered_range(session_id, start_uuid, end_uuid)
    }
    pub fn covered_range(&self, session_id: &str) -> CoveredRange {
        self.api.covered_range(session_id)
    }
    pub fn session_start_inject(&self, directory: &str) -> Result<Option<String>, MemoryError> {
        self.api.session_start_inject(directory)
    }
    pub fn load_session_memory_prompt(&self, home_dir: Option<&str>) -> String {
        self.api.load_session_memory_prompt(home_dir)
    }
    pub fn build_session_memory_update_prompt(
        &self,
        current_notes: &str,
        notes_path: &str,
    ) -> String {
        self.api
            .build_session_memory_update_prompt(current_notes, notes_path)
    }
    pub fn is_session_memory_empty(&self, content: &str) -> bool {
        self.api.is_session_memory_empty(content)
    }
    pub fn truncate_session_memory_for_compact(&self, content: &str) -> String {
        self.api.truncate_session_memory_for_compact(content)
    }
}

impl Service for MemoryAutoWorkspaceService {
    const NAME: &'static str = "codeagent.memory.auto_workspace";
}

/// Auto experience API.
pub trait MemoryAutoExperienceApi: Send + Sync {
    /// Build the three-step experience extraction prompt.
    fn build_extract_prompt(
        &self,
        memory_dir: &str,
        trajectory: &[MemoryTranscriptMessage],
        existing_experiences: &[String],
    ) -> String;
    /// State snapshot for one session.
    fn state_snapshot(&self, session_id: &str) -> ExperienceExtractionState;
    /// Clean dangling MEMORY.md pointers.
    fn validate_memory_index(&self, memory_dir: &str) -> Result<usize, MemoryError>;
    /// Find newly written files between two snapshots.
    fn extract_written_paths(&self, before: &[String], after: &[String]) -> Vec<String>;
}

/// Cordis slot `codeagent.memory.auto_experience`.
pub struct MemoryAutoExperienceService {
    pub api: Box<dyn MemoryAutoExperienceApi>,
}

impl MemoryAutoExperienceService {
    pub fn new(api: Box<dyn MemoryAutoExperienceApi>) -> Self {
        Self { api }
    }
    pub fn build_extract_prompt(
        &self,
        memory_dir: &str,
        trajectory: &[MemoryTranscriptMessage],
        existing_experiences: &[String],
    ) -> String {
        self.api
            .build_extract_prompt(memory_dir, trajectory, existing_experiences)
    }
    pub fn state_snapshot(&self, session_id: &str) -> ExperienceExtractionState {
        self.api.state_snapshot(session_id)
    }
    pub fn validate_memory_index(&self, memory_dir: &str) -> Result<usize, MemoryError> {
        self.api.validate_memory_index(memory_dir)
    }
    pub fn extract_written_paths(&self, before: &[String], after: &[String]) -> Vec<String> {
        self.api.extract_written_paths(before, after)
    }
}

impl Service for MemoryAutoExperienceService {
    const NAME: &'static str = "codeagent.memory.auto_experience";
}

/// Dream consolidation API.
pub trait MemoryDreamApi: Send + Sync {
    /// Total gate open check.
    fn is_gate_open(&self) -> bool;
    /// Pure schedule decision for time/sessions/lock ordering.
    fn schedule_decision(
        &self,
        now_ms: i64,
        last_consolidated_at_ms: i64,
        touched_sessions: u32,
        lock_acquired: bool,
    ) -> DreamGateDecision;
    /// Build the 5-phase consolidation prompt.
    fn build_consolidation_prompt(&self, memory_dir: &str, context: Option<&str>) -> String;
    /// Collect dream activity from before/after index snapshots.
    fn collect_dream_activity(
        &self,
        memory_dir: &str,
        since_ms: i64,
        before: &ExperienceIndex,
        after: &ExperienceIndex,
    ) -> DreamActivity;
    /// Generate the report text.
    fn generate_report(&self, activity: &DreamActivity) -> String;
    /// Write (append on same day) the report file.
    fn write_report(&self, memory_dir: &str, date: &str, report: &str) -> Result<(), MemoryError>;
    /// Read last consolidated timestamp (single stat).
    fn read_last_consolidated_at(&self, memory_dir: &str) -> i64;
    /// Try to acquire the cross-process consolidation lock.
    fn try_acquire_consolidation_lock(&self, memory_dir: &str) -> Option<i64>;
    /// Roll back the consolidation lock.
    fn rollback_consolidation_lock(&self, memory_dir: &str, prior_mtime_ms: i64);
}

/// Cordis slot `codeagent.memory.dream`.
pub struct MemoryDreamService {
    pub api: Box<dyn MemoryDreamApi>,
}

impl MemoryDreamService {
    pub fn new(api: Box<dyn MemoryDreamApi>) -> Self {
        Self { api }
    }
    pub fn is_gate_open(&self) -> bool {
        self.api.is_gate_open()
    }
    pub fn schedule_decision(
        &self,
        now_ms: i64,
        last_consolidated_at_ms: i64,
        touched_sessions: u32,
        lock_acquired: bool,
    ) -> DreamGateDecision {
        self.api.schedule_decision(
            now_ms,
            last_consolidated_at_ms,
            touched_sessions,
            lock_acquired,
        )
    }
    pub fn build_consolidation_prompt(&self, memory_dir: &str, context: Option<&str>) -> String {
        self.api.build_consolidation_prompt(memory_dir, context)
    }
    pub fn collect_dream_activity(
        &self,
        memory_dir: &str,
        since_ms: i64,
        before: &ExperienceIndex,
        after: &ExperienceIndex,
    ) -> DreamActivity {
        self.api
            .collect_dream_activity(memory_dir, since_ms, before, after)
    }
    pub fn generate_report(&self, activity: &DreamActivity) -> String {
        self.api.generate_report(activity)
    }
    pub fn write_report(
        &self,
        memory_dir: &str,
        date: &str,
        report: &str,
    ) -> Result<(), MemoryError> {
        self.api.write_report(memory_dir, date, report)
    }
    pub fn read_last_consolidated_at(&self, memory_dir: &str) -> i64 {
        self.api.read_last_consolidated_at(memory_dir)
    }
    pub fn try_acquire_consolidation_lock(&self, memory_dir: &str) -> Option<i64> {
        self.api.try_acquire_consolidation_lock(memory_dir)
    }
    pub fn rollback_consolidation_lock(&self, memory_dir: &str, prior_mtime_ms: i64) {
        self.api
            .rollback_consolidation_lock(memory_dir, prior_mtime_ms)
    }
}

impl Service for MemoryDreamService {
    const NAME: &'static str = "codeagent.memory.dream";
}
