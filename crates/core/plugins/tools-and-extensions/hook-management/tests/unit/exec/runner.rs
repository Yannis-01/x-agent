use super::PendingStops;
use hook_management_contracts::{HookBatchResult, HookOutcome, HookResult};

fn batch(stop_loop: bool, reason: Option<&str>) -> HookBatchResult {
    HookBatchResult {
        outcome: HookOutcome::Success,
        stop_loop,
        results: vec![HookResult {
            stop_loop,
            stop_reason: reason.map(str::to_owned),
            succeeded: true,
            ..Default::default()
        }],
        ..Default::default()
    }
}

#[test]
fn stop_loop_is_recorded_with_the_hook_reason() {
    let pending = PendingStops::default();
    pending.record("session-1", &batch(true, Some("stop requested by hook")));

    let stop = pending.take("session-1").expect("pending stop");
    assert_eq!(stop.reason, "stop requested by hook");
    assert!(pending.take("session-1").is_none());
}

#[test]
fn normal_completion_does_not_record_a_stop() {
    let pending = PendingStops::default();
    pending.record("session-1", &batch(false, None));
    assert!(pending.take("session-1").is_none());
}

#[test]
fn stop_without_a_reason_uses_the_compatibility_default() {
    let pending = PendingStops::default();
    pending.record("session-1", &batch(true, None));
    assert_eq!(
        pending.take("session-1").unwrap().reason,
        "Hook requested stop."
    );
}

#[test]
fn clearing_a_session_discards_a_stale_stop() {
    let pending = PendingStops::default();
    pending.record("session-1", &batch(true, Some("stale")));
    pending.clear("session-1");
    assert!(pending.take("session-1").is_none());
}
