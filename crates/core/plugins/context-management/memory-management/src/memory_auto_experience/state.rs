//! Per-session experience extraction state machine (coalescing and trailing cap).

use context_management_contracts::memory::{ExperienceExtractionState, PendingContext};

/// Start a run, or coalesce the pending context when a run is already in progress.
///
/// Returns `true` when the caller should start running; `false` when the context was
/// coalesced into the in-progress session's pending slot.
pub fn begin_or_coalesce(state: &mut ExperienceExtractionState, pending: PendingContext) -> bool {
    if state.in_progress {
        state.pending_context = Some(pending);
        false
    } else {
        state.in_progress = true;
        state.trailing_run_count = 0_u32;
        true
    }
}

/// Finish the current run and return the coalesced pending context when under the cap.
pub fn finish_and_next(
    state: &mut ExperienceExtractionState,
    max_trailing_runs: u32,
) -> Option<PendingContext> {
    state.in_progress = false;
    let Some(pending) = state.pending_context.take() else {
        state.trailing_run_count = 0_u32;
        return None;
    };
    if state.trailing_run_count < max_trailing_runs {
        state.trailing_run_count = state.trailing_run_count.saturating_add(1_u32);
        state.in_progress = true;
        Some(pending)
    } else {
        state.trailing_run_count = 0_u32;
        None
    }
}
