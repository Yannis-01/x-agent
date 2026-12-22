//! Tiered eviction and synchronous pre-extraction limit enforcement.

use std::{fs, path::Path, time::Instant};

use context_management_contracts::memory::{
    EnforceLimitResult, EvictDecision, EvictionConfig, EvictionResult, EvictionStats, MemoryError,
    MemoryStatEntry, MemoryStats,
};
use tracing::warn;

use crate::memory_eliminate::{
    scan::{MemoryFileInfo, scan_memory_files},
    telemetry,
};

/// Milliseconds in one day.
pub const DAY_MS: i64 = 86_400_000_i64;

/// Evaluate whether one file should be evicted under a tier.
pub fn classify_eviction(
    age_ms: i64,
    recall_count: i32,
    last_accessed_at_ms: i64,
    now_ms: i64,
    config: EvictionConfig,
    tier: u8,
) -> EvictDecision {
    let _ = (last_accessed_at_ms, now_ms);
    let config = config.sanitized();
    let protection_ms = i64::from(config.protection_days) * DAY_MS;
    if age_ms <= protection_ms {
        return EvictDecision {
            should_evict: false,
            tier: None,
            reason: "protected".into(),
        };
    }
    let (age_threshold, recall_threshold) = match tier {
        1_u8 => (
            i64::from(config.max_age_days) * DAY_MS,
            config.min_recall_count,
        ),
        2_u8 => (
            i64::from(config.max_age_days.max(2_i32) / 2_i32).max(1_i64) * DAY_MS,
            config.min_recall_count.saturating_sub(1_i32).max(0_i32),
        ),
        3_u8 => (protection_ms, i32::MAX),
        _ => {
            return EvictDecision {
                should_evict: false,
                tier: None,
                reason: "unknown_tier".into(),
            };
        }
    };
    let eligible = age_ms > age_threshold && recall_count < recall_threshold;
    EvictDecision {
        should_evict: eligible,
        tier: eligible.then_some(tier),
        reason: if eligible {
            format!("tier_{tier}")
        } else if recall_count >= recall_threshold {
            "high_recall".into()
        } else {
            "young".into()
        },
    }
}

fn lookup_stat<'a>(stats: &'a MemoryStats, relative: &str) -> Option<&'a MemoryStatEntry> {
    stats.get(relative).or_else(|| {
        Path::new(relative)
            .file_name()
            .and_then(|name| name.to_str())
            .and_then(|name| stats.get(name))
    })
}

fn file_age_and_stats(file: &MemoryFileInfo, stats: &MemoryStats, now_ms: i64) -> (i64, i32, i64) {
    let age_ms = (now_ms - file.mtime_ms).max(0_i64);
    let stat = lookup_stat(stats, &file.relative);
    let recall_count = stat.map_or(0_i32, |entry| entry.recall_count.max(0_i32));
    let last_accessed = stat
        .map(|entry| i64::try_from(entry.last_accessed_at_ms).unwrap_or(i64::MAX))
        .filter(|value| *value > 0_i64)
        .unwrap_or(file.mtime_ms);
    (age_ms, recall_count, last_accessed)
}

/// Select eviction candidates for one tier, oldest-accessed first.
pub fn select_tier_candidates(
    files: &[MemoryFileInfo],
    stats: &MemoryStats,
    now_ms: i64,
    config: EvictionConfig,
    tier: u8,
) -> Vec<MemoryFileInfo> {
    let mut candidates: Vec<(i64, MemoryFileInfo)> = files
        .iter()
        .filter_map(|file| {
            let (age_ms, recall_count, last_accessed) = file_age_and_stats(file, stats, now_ms);
            let decision =
                classify_eviction(age_ms, recall_count, last_accessed, now_ms, config, tier);
            decision
                .should_evict
                .then_some((last_accessed, file.clone()))
        })
        .collect();
    candidates.sort_by(|left, right| {
        left.0
            .cmp(&right.0)
            .then_with(|| left.1.relative.cmp(&right.1.relative))
    });
    candidates.into_iter().map(|(_, file)| file).collect()
}

struct PassOutcome {
    result: EvictionResult,
    tiers_used: Vec<u8>,
    scan_failed: bool,
}

fn counters(
    files: &[MemoryFileInfo],
    stats: &MemoryStats,
    now_ms: i64,
    config: EvictionConfig,
) -> EvictionStats {
    let mut telemetry = EvictionStats {
        scanned_count: u32::try_from(files.len()).unwrap_or(u32::MAX),
        ..EvictionStats::default()
    };
    let protection_ms = i64::from(config.protection_days) * DAY_MS;
    let min_recall_ms = i64::from(config.max_age_days) * DAY_MS;
    for file in files {
        let (age_ms, recall_count, _) = file_age_and_stats(file, stats, now_ms);
        if age_ms <= protection_ms {
            telemetry.protected_count = telemetry.protected_count.saturating_add(1_u32);
            telemetry.young_count = telemetry.young_count.saturating_add(1_u32);
        } else if age_ms <= min_recall_ms && recall_count >= config.min_recall_count {
            telemetry.high_recall_count = telemetry.high_recall_count.saturating_add(1_u32);
        }
    }
    telemetry
}

fn delete_one(
    file: &MemoryFileInfo,
    memory_dir: &str,
    reason: &str,
    outcome: &mut PassOutcome,
    emitter: &dyn crate::memory_eliminate::MemoryEliminateEventEmitter,
) -> bool {
    match fs::remove_file(&file.path) {
        Ok(()) => {
            outcome.result.evicted_count = outcome.result.evicted_count.saturating_add(1_u32);
            outcome.result.evicted_files.push(file.relative.clone());
            emitter.emit_delete(context_management_contracts::memory::MemoryDeletePayload {
                memory_dir: memory_dir.to_owned(),
                filename: file.relative.clone(),
                reason: reason.to_owned(),
            });
            true
        }
        Err(error) => {
            outcome
                .result
                .errors
                .push(format!("{}: {}", file.relative, error.kind()));
            agent_telemetry::event!(Warn, "memory_eviction_unlink_failed");
            warn!(
                target: "codeagent_memory_eliminate",
                error_kind = ?error.kind(),
                "memory_eviction_unlink_failed"
            );
            false
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn run_eviction_pass(
    memory_dir: &str,
    config: EvictionConfig,
    stats: &MemoryStats,
    now_ms: i64,
    emitter: &dyn crate::memory_eliminate::MemoryEliminateEventEmitter,
    reason: &str,
    signal: Option<&context_management_contracts::CancellationToken>,
) -> PassOutcome {
    let initial_count = scan_memory_files(memory_dir)
        .map(|files| i32::try_from(files.len()).unwrap_or(i32::MAX))
        .unwrap_or(0_i32);
    let mut outcome = PassOutcome {
        result: EvictionResult::default(),
        tiers_used: Vec::new(),
        scan_failed: false,
    };
    let mut current_count = initial_count;
    for tier in 1_u8..=3_u8 {
        if current_count <= config.max_files {
            break;
        }
        if signal.is_some_and(|token| token.is_cancelled()) {
            break;
        }
        let files = match scan_memory_files(memory_dir) {
            Ok(files) => files,
            Err(_) => {
                outcome.scan_failed = true;
                break;
            }
        };
        current_count = i32::try_from(files.len()).unwrap_or(i32::MAX);
        if current_count <= config.max_files {
            break;
        }
        let candidates = select_tier_candidates(&files, stats, now_ms, config, tier);
        let mut evicted_this_tier = 0_u32;
        for candidate in candidates {
            if current_count <= config.max_files {
                break;
            }
            if signal.is_some_and(|token| token.is_cancelled()) {
                break;
            }
            if delete_one(&candidate, memory_dir, reason, &mut outcome, emitter) {
                current_count -= 1_i32;
                evicted_this_tier = evicted_this_tier.saturating_add(1_u32);
            }
        }
        if evicted_this_tier > 0_u32 {
            outcome.tiers_used.push(tier);
        }
    }
    outcome
}

/// Evict memory files until the directory is within `config.max_files`.
pub fn evict_memories_with_stats(
    memory_dir: &str,
    config: EvictionConfig,
    stats: &MemoryStats,
    now_ms: i64,
    emitter: &dyn crate::memory_eliminate::MemoryEliminateEventEmitter,
    reason: &str,
) -> Result<EvictionResult, MemoryError> {
    let config = config.sanitized();
    let operation_id = uuid::Uuid::new_v4().to_string();
    evict_memories_with_stats_operation(
        memory_dir,
        config,
        stats,
        now_ms,
        emitter,
        reason,
        &operation_id,
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn evict_memories_with_stats_operation(
    memory_dir: &str,
    config: EvictionConfig,
    stats: &MemoryStats,
    now_ms: i64,
    emitter: &dyn crate::memory_eliminate::MemoryEliminateEventEmitter,
    reason: &str,
    operation_id: &str,
) -> Result<EvictionResult, MemoryError> {
    let config = config.sanitized();
    let start = Instant::now();
    let initial = scan_memory_files(memory_dir)?;
    let initial_count = u32::try_from(initial.len()).unwrap_or(u32::MAX);
    if i32::try_from(initial_count).unwrap_or(i32::MAX) <= config.max_files {
        return Ok(EvictionResult::default());
    }
    telemetry::emit_eviction_started(operation_id, config.max_files, &config, Some(initial_count));
    let outcome = run_eviction_pass(memory_dir, config, stats, now_ms, emitter, reason, None);
    let duration_ms = u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX);
    let mut telemetry_stats = counters(&initial, stats, now_ms, config);
    telemetry_stats.evicted_count = outcome.result.evicted_count;
    telemetry_stats.delete_failed_count =
        u32::try_from(outcome.result.errors.len()).unwrap_or(u32::MAX);
    telemetry_stats.candidate_count = outcome.result.evicted_count;
    if outcome.result.evicted_count == 0_u32 {
        let reason = if telemetry_stats.protected_count == initial_count {
            "all_protected"
        } else {
            "no_candidate"
        };
        telemetry::emit_eviction_skipped(
            operation_id,
            reason,
            initial_count,
            telemetry_stats.protected_count,
            duration_ms,
        );
    } else {
        telemetry::emit_eviction_completed(operation_id, &telemetry_stats, duration_ms);
    }
    Ok(outcome.result)
}

/// Synchronously enforce the memory file limit before extraction.
pub fn enforce_memory_limit_with_stats(
    memory_dir: &str,
    signal: &context_management_contracts::CancellationToken,
    config: EvictionConfig,
    stats: &MemoryStats,
    now_ms: i64,
    emitter: &dyn crate::memory_eliminate::MemoryEliminateEventEmitter,
) -> Result<EnforceLimitResult, MemoryError> {
    let config = config.sanitized();
    let Ok(initial) = scan_memory_files(memory_dir) else {
        return Ok(EnforceLimitResult::default());
    };
    let current = i32::try_from(initial.len()).unwrap_or(i32::MAX);
    if current <= config.max_files {
        return Ok(EnforceLimitResult::default());
    }
    let operation_id = uuid::Uuid::new_v4().to_string();
    telemetry::emit_enforce_started(
        &operation_id,
        u32::try_from(initial.len()).unwrap_or(u32::MAX),
        config.max_files,
    );
    let outcome = run_eviction_pass(
        memory_dir,
        config,
        stats,
        now_ms,
        emitter,
        "enforce_limit",
        Some(signal),
    );
    let remaining = if outcome.scan_failed {
        -1_i64
    } else {
        i64::try_from(
            scan_memory_files(memory_dir)
                .map(|files| files.len())
                .unwrap_or(0_usize),
        )
        .unwrap_or(-1_i64)
    };
    telemetry::emit_enforce_completed(
        &operation_id,
        &outcome.tiers_used,
        outcome.result.evicted_count,
        remaining,
        config.max_files,
    );
    Ok(EnforceLimitResult {
        evicted_count: outcome.result.evicted_count,
        tiers_used: outcome.tiers_used,
    })
}
