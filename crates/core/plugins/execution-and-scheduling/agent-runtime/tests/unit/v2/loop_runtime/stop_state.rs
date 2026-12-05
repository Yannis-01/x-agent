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

#[test]
fn the_same_error_is_retried_at_most_once() {
    let mut state = StopState::new();
    assert!(!state.already_retried(LoopErrorReason::Transient));
    // 第 1 轮出错后决定重试；重试的那一轮再次出现同一个错误时不再重试。
    state.retrying(LoopErrorReason::Transient);
    assert!(state.already_retried(LoopErrorReason::Transient));
}

#[test]
fn a_different_error_or_a_clean_turn_earns_a_new_retry() {
    let mut state = StopState::new();
    state.retrying(LoopErrorReason::Transient);
    assert!(!state.already_retried(LoopErrorReason::ContextLimitExceeded));
    // 一轮正常结束后，同一个错误重新获得一次重试机会。
    state.turn_settled();
    assert!(!state.already_retried(LoopErrorReason::Transient));
}
