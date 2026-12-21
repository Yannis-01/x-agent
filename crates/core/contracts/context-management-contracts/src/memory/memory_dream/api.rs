//! memory-dream business traits.

use crate::memory::common::error::MemoryError;
use crate::memory::memory_dream::types::{DreamActivity, DreamGateDecision};
use crate::memory::memory_experience::types::ExperienceIndex;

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
