//! Stop hook 出参到续推决定的方言转换。
use hook_management_contracts::{HookBatchResult, HookDecision, HookOutcome};

use super::stop_continuation;

fn batch(decision: Option<HookDecision>) -> HookBatchResult {
    HookBatchResult {
        outcome: HookOutcome::Success,
        decision,
        ..Default::default()
    }
}

#[test]
fn no_opinion_defers_to_the_continuation_chain() {
    assert!(stop_continuation(&batch(None)).is_none());
}

#[test]
fn continue_false_stops_the_loop() {
    let mut b = batch(None);
    b.stop_loop = true;
    let c = stop_continuation(&b).unwrap();
    assert!(!c.is_continue);
}

#[test]
fn deny_blocks_stopping_and_feeds_back() {
    let mut b = batch(Some(HookDecision::Deny));
    b.additional_contexts.push("keep going".into());
    let c = stop_continuation(&b).unwrap();
    assert!(c.is_continue);
    assert_eq!(c.input.as_deref(), Some("keep going"));
}

#[test]
fn blocking_error_forces_continuation() {
    let mut b = batch(None);
    b.blocking_errors.push("blocked".into());
    let c = stop_continuation(&b).unwrap();
    assert!(c.is_continue);
    assert_eq!(c.input.as_deref(), Some("blocked"));
}

#[test]
fn allow_permits_stopping() {
    let c = stop_continuation(&batch(Some(HookDecision::Allow))).unwrap();
    assert!(!c.is_continue);
}
