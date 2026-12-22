//! Memory dream plugin.
//!
//! Background consolidation scheduling, cross-process lock, 5-phase prompt,
//! dream task lifecycle, activity report and post-consolidation sync.

pub(crate) mod activity;
pub(crate) mod config;
pub(crate) mod coordinator;
pub(crate) mod env_access;
pub(crate) mod events;
pub(crate) mod gate;
pub(crate) mod index;
pub(crate) mod lock;
pub(crate) mod paths;
pub(crate) mod prompt;
pub(crate) mod tasks;

pub use crate::descriptor::{DESCRIPTOR, PLUGIN_ID};
pub use crate::plugin::memory_dream::{MemoryDreamPlugin, REGISTRANT};
pub use crate::plugin::{Activation, Factory};
pub use activity::{collect_activity, generate_report, write_report};
pub use config::{
    DREAM_FORK_TIMEOUT_MS, DreamConfig, SESSION_SCAN_THROTTLE_MS, apply_env_overrides,
    read_dream_config,
};
pub use context_management_contracts::memory::{
    DreamActivity, DreamGateDecision, DreamGateReason, DreamScheduleConfig,
};
pub use coordinator::{
    DreamEventEmitter, DreamExecutionOutcome, DreamExecutor, DreamRequest, DreamRunSummary,
    MemoryDream, NoopDreamEventEmitter, NoopDreamExecutor, process_probe, schedule_decision_for,
};
pub use events::{
    DreamAbortedEvent, DreamCompletedEvent, DreamFailedEvent, DreamProgressEvent,
    DreamStartedEvent, EVENT_SOURCE, format_rfc3339_ms, public_envelope,
};
pub use gate::{launch_allows_dream, schedule_decision, should_scan_sessions};
pub use index::{
    diff_changed_files, memory_type_of_file, read_index_file, rebuild_experience_index_files,
    snapshot_memory_files, tokenize_field, validate_memory_index,
};
pub use lock::{
    ConsolidationLockInspection, DefaultProcessProbe, ProcessProbe, default_process_probe,
    file_mtime_ms, inspect_consolidation_lock, read_last_consolidated_at,
    rollback_consolidation_lock, schedule_last_consolidated_at, try_acquire_consolidation_lock,
    try_acquire_consolidation_lock_as,
};
pub use paths::derive_memory_dir;
pub use prompt::{build_consolidation_prompt, format_date_utc, redact_error, redact_secrets};
pub use tasks::DreamTaskRegistry;

use context_management_contracts::memory::{ExperienceIndex, MemoryDreamApi, MemoryError};

impl MemoryDreamApi for MemoryDream {
    fn is_gate_open(&self) -> bool {
        MemoryDream::is_gate_open(self)
    }
    fn schedule_decision(
        &self,
        now_ms: i64,
        last_consolidated_at_ms: i64,
        touched_sessions: u32,
        lock_acquired: bool,
    ) -> DreamGateDecision {
        let config = self.config();
        gate::schedule_decision(
            now_ms,
            last_consolidated_at_ms,
            touched_sessions,
            lock_acquired,
            &config.schedule,
            config.auto_memory_enabled && !config.remote,
            config.auto_dream_enabled,
        )
    }
    fn build_consolidation_prompt(&self, memory_dir: &str, context: Option<&str>) -> String {
        build_consolidation_prompt(memory_dir, context)
    }
    fn collect_dream_activity(
        &self,
        memory_dir: &str,
        since_ms: i64,
        before: &ExperienceIndex,
        after: &ExperienceIndex,
    ) -> DreamActivity {
        let stats = self.stats_map(memory_dir);
        activity::collect_activity(memory_dir, since_ms, before, after, &stats)
    }
    fn generate_report(&self, activity: &DreamActivity) -> String {
        generate_report(activity)
    }
    fn write_report(&self, memory_dir: &str, date: &str, report: &str) -> Result<(), MemoryError> {
        write_report(memory_dir, date, report)
    }
    fn read_last_consolidated_at(&self, memory_dir: &str) -> i64 {
        read_last_consolidated_at(memory_dir)
    }
    fn try_acquire_consolidation_lock(&self, memory_dir: &str) -> Option<i64> {
        let config = self.config();
        try_acquire_consolidation_lock(
            memory_dir,
            now_ms_for_service(),
            config.lock_stale_ms,
            &default_process_probe(),
        )
    }
    fn rollback_consolidation_lock(&self, memory_dir: &str, prior_mtime_ms: i64) {
        rollback_consolidation_lock(memory_dir, prior_mtime_ms)
    }
}

fn now_ms_for_service() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()
        .and_then(|duration| i64::try_from(duration.as_millis()).ok())
        .unwrap_or(0_i64)
}
