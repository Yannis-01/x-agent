//! 成员状态迁移表：由外部动作/事件驱动，纯函数，不读写档案。

use super::*;

#[test]
fn spawn_creates_a_running_member() {
    let transition = transition(None, MemberTrigger::Spawned);
    assert_eq!(transition.next, Some(MemberStatus::Running));
    assert!(transition.changed);
}

#[test]
fn settling_a_running_round_moves_to_idle() {
    let transition = transition(Some(MemberStatus::Running), MemberTrigger::RoundSettled);
    assert_eq!(transition.next, Some(MemberStatus::Idle));
    assert!(transition.changed);
}

#[test]
fn a_new_round_moves_idle_back_to_running() {
    let transition = transition(Some(MemberStatus::Idle), MemberTrigger::RoundStarted);
    assert_eq!(transition.next, Some(MemberStatus::Running));
    assert!(transition.changed);
}

#[test]
fn close_request_is_idempotent() {
    let first = transition(Some(MemberStatus::Running), MemberTrigger::CloseRequested);
    assert_eq!(first.next, Some(MemberStatus::ShutdownRequested));
    let second = transition(
        Some(MemberStatus::ShutdownRequested),
        MemberTrigger::CloseRequested,
    );
    assert_eq!(second.next, Some(MemberStatus::ShutdownRequested));
    assert!(!second.changed, "a duplicate close request changes nothing");
}

#[test]
fn rejection_returns_to_running() {
    let transition = transition(
        Some(MemberStatus::ShutdownRequested),
        MemberTrigger::CloseRejected,
    );
    assert_eq!(transition.next, Some(MemberStatus::Running));
}

#[test]
fn acceptance_removes_the_member() {
    let transition = transition(
        Some(MemberStatus::ShutdownRequested),
        MemberTrigger::CloseAccepted,
    );
    assert_eq!(transition.next, None, "accepted close removes the member");
    assert!(transition.changed);
}

#[test]
fn termination_and_disband_remove_from_any_state() {
    for current in [
        MemberStatus::Running,
        MemberStatus::Idle,
        MemberStatus::ShutdownRequested,
    ] {
        assert_eq!(
            transition(Some(current), MemberTrigger::Terminated).next,
            None
        );
        assert_eq!(
            transition(Some(current), MemberTrigger::Disbanded).next,
            None
        );
    }
}

#[test]
fn offline_recovery_from_a_close_request_returns_to_idle() {
    let transition = transition(
        Some(MemberStatus::ShutdownRequested),
        MemberTrigger::OfflineRecovered,
    );
    assert_eq!(transition.next, Some(MemberStatus::Idle));
    assert!(transition.changed);
}

#[test]
fn an_unexpected_trigger_keeps_the_current_state() {
    let transition = transition(Some(MemberStatus::Idle), MemberTrigger::RoundSettled);
    assert_eq!(transition.next, Some(MemberStatus::Idle));
    assert!(!transition.changed, "an unrelated trigger is a no-op");
}
