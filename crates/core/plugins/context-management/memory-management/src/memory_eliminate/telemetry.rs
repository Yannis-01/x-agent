//! Structured telemetry for elimination and limit enforcement.

use std::{
    collections::hash_map::DefaultHasher,
    hash::{Hash, Hasher},
};

/// Stable hash of a directory path (paths are never logged in clear text).
pub fn dir_hash(memory_dir: &str) -> u64 {
    let mut hasher = DefaultHasher::new();
    memory_dir.hash(&mut hasher);
    hasher.finish()
}

/// Emit `memory.dir_counts`.
pub(crate) fn emit_dir_counts(memory_dir: &str, file_count: u32, memory_type: &str) {
    agent_telemetry::event!(Info, "memory.dir_counts");
    tracing::info!(
        target: "codeagent_memory_eliminate",
        dir_hash = dir_hash(memory_dir),
        file_count,
        memory_type,
        "memory.dir_counts"
    );
}

/// Emit `memory.eviction.triggered`.
pub(crate) fn emit_eviction_triggered(
    operation_id: &str,
    current_file_count: u32,
    threshold: i32,
    trigger_source: &str,
    config: &context_management_contracts::memory::EvictionConfig,
) {
    agent_telemetry::event!(Info, "memory.eviction.triggered");
    tracing::info!(
        target: "codeagent_memory_eliminate",
        operation_id,
        current_file_count,
        threshold,
        trigger_source,
        max_age_days = config.max_age_days,
        min_recall_count = config.min_recall_count,
        protection_days = config.protection_days,
        "memory.eviction.triggered"
    );
}

/// Emit `memory.eviction.started`.
pub(crate) fn emit_eviction_started(
    operation_id: &str,
    threshold: i32,
    config: &context_management_contracts::memory::EvictionConfig,
    current_file_count: Option<u32>,
) {
    agent_telemetry::event!(Info, "memory.eviction.started");
    tracing::info!(
        target: "codeagent_memory_eliminate",
        operation_id,
        threshold,
        max_age_days = config.max_age_days,
        min_recall_count = config.min_recall_count,
        protection_days = config.protection_days,
        current_file_count,
        "memory.eviction.started"
    );
}

/// Emit `memory.eviction.completed`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn emit_eviction_completed(
    operation_id: &str,
    stats: &context_management_contracts::memory::EvictionStats,
    duration_ms: u64,
) {
    agent_telemetry::event!(Info, "memory.eviction.completed");
    tracing::info!(
        target: "codeagent_memory_eliminate",
        operation_id,
        scanned_count = stats.scanned_count,
        candidate_count = stats.candidate_count,
        evicted_count = stats.evicted_count,
        delete_failed_count = stats.delete_failed_count,
        protected_count = stats.protected_count,
        high_recall_count = stats.high_recall_count,
        young_count = stats.young_count,
        duration_ms,
        "memory.eviction.completed"
    );
}

/// Emit `memory.eviction.skipped`.
pub(crate) fn emit_eviction_skipped(
    operation_id: &str,
    reason: &str,
    scanned_count: u32,
    protected_count: u32,
    duration_ms: u64,
) {
    agent_telemetry::event!(Info, "memory.eviction.skipped");
    tracing::info!(
        target: "codeagent_memory_eliminate",
        operation_id,
        reason,
        scanned_count,
        protected_count,
        duration_ms,
        "memory.eviction.skipped"
    );
}

/// Emit `memory.eviction.failed`.
pub(crate) fn emit_eviction_failed(operation_id: &str, error_kind: &str) {
    agent_telemetry::event!(Warn, "memory.eviction.failed");
    tracing::warn!(
        target: "codeagent_memory_eliminate",
        operation_id,
        failure_stage = "scan",
        error_kind,
        "memory.eviction.failed"
    );
}

/// Emit `memory.enforce_limit.started`.
pub(crate) fn emit_enforce_started(operation_id: &str, current_file_count: u32, max_files: i32) {
    agent_telemetry::event!(Info, "memory.enforce_limit.started");
    tracing::info!(
        target: "codeagent_memory_eliminate",
        operation_id,
        current_file_count,
        max_files,
        trigger_source = "pre_extraction",
        "memory.enforce_limit.started"
    );
}

/// Emit `memory.enforce_limit.completed`.
pub(crate) fn emit_enforce_completed(
    operation_id: &str,
    tiers_used: &[u8],
    total_evicted: u32,
    remaining_count: i64,
    max_files: i32,
) {
    agent_telemetry::event!(Info, "memory.enforce_limit.completed");
    tracing::info!(
        target: "codeagent_memory_eliminate",
        operation_id,
        tiers_used = ?tiers_used,
        total_evicted,
        remaining_count,
        max_files,
        "memory.enforce_limit.completed"
    );
}
