//! Dream scheduling gate (cheapest first: time → sessions → lock).

use context_management_contracts::memory::{
    DreamGateDecision, DreamGateReason, DreamScheduleConfig,
};

/// Pure schedule decision in cheapest-first order.
pub fn schedule_decision(
    now_ms: i64,
    last_consolidated_at_ms: i64,
    touched_sessions: u32,
    lock_acquired: bool,
    config: &DreamScheduleConfig,
    auto_memory_enabled: bool,
    auto_dream_enabled: bool,
) -> DreamGateDecision {
    if !auto_memory_enabled || !auto_dream_enabled {
        return DreamGateDecision {
            allowed: false,
            reason: DreamGateReason::Disabled,
        };
    }
    let min_hours_ms = i64::from(config.min_hours) * 3_600_000_i64;
    if last_consolidated_at_ms > 0_i64
        && now_ms.saturating_sub(last_consolidated_at_ms) < min_hours_ms
    {
        return DreamGateDecision {
            allowed: false,
            reason: DreamGateReason::NotEnoughHours,
        };
    }
    if touched_sessions < config.min_sessions {
        return DreamGateDecision {
            allowed: false,
            reason: DreamGateReason::NotEnoughSessions,
        };
    }
    if !lock_acquired {
        return DreamGateDecision {
            allowed: false,
            reason: DreamGateReason::LockHeld,
        };
    }
    DreamGateDecision {
        allowed: true,
        reason: DreamGateReason::Allowed,
    }
}

/// Whether the session touch scan is allowed after the throttle interval.
pub fn should_scan_sessions(now_ms: i64, last_scan_ms: i64) -> bool {
    last_scan_ms == 0_i64
        || now_ms.saturating_sub(last_scan_ms)
            >= crate::memory_dream::config::SESSION_SCAN_THROTTLE_MS
}

/// Whether a launch mode allows turn-end dream scheduling.
pub fn launch_allows_dream(non_interactive: bool) -> bool {
    !non_interactive
}
