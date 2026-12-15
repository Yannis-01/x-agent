use codeagent_plugin_agent_runtime::dispatch_work::DispatchWork;
use core_contracts::{SessionId, TurnId};

#[test]
fn reservations_are_exclusive_per_session_and_blocks_follow_turn_versions() {
    let mut work = DispatchWork::<(), ()>::default();
    let session = SessionId::from("session");
    let turn = TurnId::from("turn");
    let cancel = work.reserve(&session, &turn, 1, true, None).unwrap();
    assert!(work.reserve(&session, &turn, 1, true, None).is_none());
    work.cancel_running();
    assert!(cancel.is_cancelled());
    work.release(&session);
    work.block(turn.clone(), 1, None, false);
    work.retain_current([(&turn, 1, false)]);
    assert!(work.reserve(&session, &turn, 1, true, None).is_none());
    work.retain_current([(&turn, 2, false)]);
    assert!(work.reserve(&session, &turn, 2, true, None).is_some());
}

#[test]
fn a_session_reservation_does_not_block_another_session() {
    let mut work = DispatchWork::<(), ()>::default();
    let first = SessionId::from("first");
    let second = SessionId::from("second");
    let active = TurnId::from("active");
    let queued = TurnId::from("queued");
    assert!(work.reserve(&first, &active, 1, true, None).is_some());
    assert!(work.reserve(&first, &queued, 1, true, None).is_none());
    assert!(work.reserve(&second, &active, 1, true, None).is_some());
    work.release(&first);
    // The queued turn was cancelled before it became eligible.
    assert!(work.reserve(&first, &queued, 2, false, None).is_none());
    assert!(work.reserve(&first, &active, 2, true, None).is_some());
}
