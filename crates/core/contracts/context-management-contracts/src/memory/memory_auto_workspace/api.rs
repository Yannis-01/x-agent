//! memory-auto-workspace business traits.

use crate::memory::common::error::MemoryError;
use crate::memory::common::types::MemoryTranscriptMessage;
use crate::memory::memory_auto_workspace::types::{
    CoveredRange, GateConfigParams, GateInput, GateResult, GateSignalsResult,
};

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
