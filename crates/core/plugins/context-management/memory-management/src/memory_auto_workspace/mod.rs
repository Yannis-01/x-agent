//! Auto workspace memory plugin.
//!
//! Six-step gate decision, durable signals, eligible-delta construction,
//! circuit breaker, fork extraction, session memory channel and prompt section.

pub(crate) mod config;
pub(crate) mod coordinator;
pub(crate) mod delta;
pub(crate) mod env_access;
pub(crate) mod executor;
pub(crate) mod gate;
pub(crate) mod paths;
pub(crate) mod prompt;
pub(crate) mod session_memory;
pub(crate) mod tool;
pub(crate) mod tracker;
pub(crate) mod transcript;

pub use crate::descriptor::{DESCRIPTOR, PLUGIN_ID};
pub use crate::plugin::memory_auto_workspace::{
    MEMORY_SECTION_NAME, MEMORY_SECTION_PRIORITY, MemoryAutoWorkspacePlugin,
};
pub use crate::plugin::{Activation, Factory};
pub use config::{
    AutoWorkspaceConfig, apply_env_overrides, apply_settings_document,
    is_remote_without_memory_base, read_workspace_config,
};
pub use coordinator::{
    GateOutcome, MemoryAutoWorkspace, MemoryAutoWorkspaceEventEmitter,
    NoopMemoryAutoWorkspaceEventEmitter, NoopSessionSystemMessageEmitter,
    SessionSystemMessageEmitter, TurnEndRequest,
};
pub use delta::{
    advance_cursor, cleanup_before_cursor, construct_eligible_delta, has_memory_writes_since,
    path_within_directory, reconcile_covered_range, record_covered_range,
};
pub use executor::{
    ExtractionOutcome, ExtractionRequest, ForkExecutor, NoopForkExecutor, build_extract_prompt,
    build_extract_prompt_for_directory, extractor_system_prompt, format_eligible_delta,
    format_manifest, sanitize_written_paths,
};
pub use gate::{
    DURABLE_SIGNAL_PATTERNS, DurableSignalClass, DurableSignalPattern, check_circuit_breaker,
    compute_gate_signals, estimate_delta_tokens, evaluate_gate, has_durable_signal, is_abort_error,
    record_failure, record_success, role_label,
};
pub use paths::{memory_base, resolve_memory_dir};
pub use prompt::{
    MAX_ENTRYPOINT_BYTES, MAX_ENTRYPOINT_LINES, MAX_SCAN_FILES, build_memory_lines,
    build_memory_prompt, diff_written_files, ensure_memory_dir_exists, memory_type_of_file,
    scan_memory_directory, session_start_inject, snapshot_memory_files,
    truncate_entrypoint_content, validate_memory_index,
};
pub use session_memory::{
    ATTACHMENT_SESSION_MEMORY_PROMPT, COMPACT_SECTION_CHAR_LIMIT, DEFAULT_SESSION_MEMORY_TEMPLATE,
    SECTION_TOKEN_LIMIT, SESSION_MEMORY_GATE_ENABLED, SESSION_MEMORY_SECTION_COUNT,
    SectionAnalysis, SessionMemoryInjectionState, TOTAL_TOKEN_LIMIT, analyze_section_sizes,
    build_session_memory_update_prompt, compact_session_notes, is_session_memory_empty,
    load_session_memory_prompt, read_session_notes, session_memory_base, session_memory_config_dir,
    session_memory_prompt_attachment, session_notes_path, setup_session_memory_file,
    should_extract_session_memory, substitute_variables, truncate_session_memory,
    truncate_session_memory_for_compact, write_session_notes,
};
pub use tool::{ToolProjector, can_use_tool, project_tool_schemas, resolve_write_path};
pub use transcript::session_messages_to_transcript;

use context_management_contracts::memory::{
    CoveredRange, GateConfigParams, GateInput, GateResult, GateSignalsResult,
    MemoryAutoWorkspaceApi, MemoryError, MemoryTranscriptMessage,
};

impl MemoryAutoWorkspace {
    /// Evaluate a gate input.
    pub fn evaluate_gate(&self, input: &GateInput) -> GateResult {
        evaluate_gate(input)
    }

    /// Construct eligible delta.
    pub fn construct_eligible_delta(
        &self,
        raw_delta: &[MemoryTranscriptMessage],
        covered: &CoveredRange,
    ) -> Vec<MemoryTranscriptMessage> {
        construct_eligible_delta(raw_delta, covered)
    }

    /// Compute gate signals.
    pub fn compute_gate_signals(
        &self,
        messages: &[MemoryTranscriptMessage],
        context_pressure_ratio: f64,
        config: &GateConfigParams,
    ) -> GateSignalsResult {
        compute_gate_signals(messages, context_pressure_ratio, config)
    }

    /// Session start memory section injection.
    pub fn session_start_inject(&self, directory: &str) -> Result<Option<String>, MemoryError> {
        let config = self.config();
        let memory_dir = resolve_memory_dir(directory, config.auto_memory_directory.as_deref());
        session_start_inject(&memory_dir, config.auto_memory_enabled)
    }

    /// Load session memory template.
    pub fn load_session_memory_prompt(&self, home_dir: Option<&str>) -> String {
        load_session_memory_prompt(home_dir)
    }

    /// Build session memory update prompt.
    pub fn build_session_memory_update_prompt(
        &self,
        current_notes: &str,
        notes_path: &str,
    ) -> String {
        build_session_memory_update_prompt(current_notes, notes_path)
    }

    /// Detect empty session memory.
    pub fn is_session_memory_empty(&self, content: &str) -> bool {
        is_session_memory_empty(content)
    }

    /// Truncate session memory for compact.
    pub fn truncate_session_memory_for_compact(&self, content: &str) -> String {
        truncate_session_memory_for_compact(content)
    }
}

impl MemoryAutoWorkspaceApi for MemoryAutoWorkspace {
    fn evaluate_gate(&self, input: &GateInput) -> GateResult {
        evaluate_gate(input)
    }
    fn construct_eligible_delta(
        &self,
        raw_delta: &[MemoryTranscriptMessage],
        covered: &CoveredRange,
    ) -> Vec<MemoryTranscriptMessage> {
        construct_eligible_delta(raw_delta, covered)
    }
    fn compute_gate_signals(
        &self,
        messages: &[MemoryTranscriptMessage],
        context_pressure_ratio: f64,
        config: &GateConfigParams,
    ) -> GateSignalsResult {
        compute_gate_signals(messages, context_pressure_ratio, config)
    }
    fn reconcile_memory_cursor(
        &self,
        session_id: &str,
        new_anchor_uuid: Option<&str>,
        remaining_ids: &[String],
    ) {
        self.reconcile_cursor(session_id, new_anchor_uuid, remaining_ids)
    }
    fn record_covered_range(&self, session_id: &str, start_uuid: &str, end_uuid: &str) {
        self.record_range(session_id, start_uuid, end_uuid)
    }
    fn covered_range(&self, session_id: &str) -> CoveredRange {
        MemoryAutoWorkspace::covered_range(self, session_id)
    }
    fn session_start_inject(&self, directory: &str) -> Result<Option<String>, MemoryError> {
        MemoryAutoWorkspace::session_start_inject(self, directory)
    }
    fn load_session_memory_prompt(&self, home_dir: Option<&str>) -> String {
        load_session_memory_prompt(home_dir)
    }
    fn build_session_memory_update_prompt(&self, current_notes: &str, notes_path: &str) -> String {
        build_session_memory_update_prompt(current_notes, notes_path)
    }
    fn is_session_memory_empty(&self, content: &str) -> bool {
        is_session_memory_empty(content)
    }
    fn truncate_session_memory_for_compact(&self, content: &str) -> String {
        truncate_session_memory_for_compact(content)
    }
}
