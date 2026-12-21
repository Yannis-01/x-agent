//! memory-dream Cordis service slot.

use cordis_rs::Service;

use crate::memory::common::error::MemoryError;
use crate::memory::memory_dream::api::MemoryDreamApi;
use crate::memory::memory_dream::types::{DreamActivity, DreamGateDecision};
use crate::memory::memory_experience::types::ExperienceIndex;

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
