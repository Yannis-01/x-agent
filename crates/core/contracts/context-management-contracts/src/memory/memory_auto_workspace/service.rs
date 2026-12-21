//! memory-auto-workspace Cordis service slot.

use cordis_rs::Service;

use crate::memory::common::error::MemoryError;
use crate::memory::common::types::MemoryTranscriptMessage;
use crate::memory::memory_auto_workspace::api::MemoryAutoWorkspaceApi;
use crate::memory::memory_auto_workspace::types::{
    CoveredRange, GateConfigParams, GateInput, GateResult, GateSignalsResult,
};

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
