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
