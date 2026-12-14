use super::*;
use agent_runtime_contracts::execution_and_scheduling::{LoopOutcome, StopReason};

#[test]
fn fresh_state_allows_work_and_completes() {
    let state = StopState::new();
    assert!(!state.blocked());
    assert_eq!(state.outcome(), LoopOutcome::Completed);
}

#[test]
fn first_stop_reason_is_kept() {
    let mut state = StopState::new();
    state.stop(StopReason::MaxTurns);
    state.stop(StopReason::MaxTokens);
    assert_eq!(state.stop_reason(), Some(&StopReason::MaxTurns));
    assert_eq!(state.outcome(), LoopOutcome::Stopped);
}

#[test]
fn interruption_overrides_stop_and_failure() {
    for prepare in [
        |state: &mut StopState| state.stop(StopReason::MaxTurns),
        |state: &mut StopState| state.fail(),
    ] {
        let mut state = StopState::new();
        prepare(&mut state);
        state.interrupt();
        assert!(state.interrupted());
        assert_eq!(state.outcome(), LoopOutcome::Interrupted);
    }
}
