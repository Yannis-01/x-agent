//! 成员进度表：登记、阶段更新、未知会话忽略与删除。

use super::*;

/// 一个成员会话标识。
fn session() -> SessionId {
    SessionId::from("member-session")
}

#[test]
fn a_tracked_member_starts_in_spawning() {
    let progress = TeamProgress::new();
    progress.track(session());

    let snapshot = progress
        .snapshot(&session())
        .expect("the member is tracked");
    assert_eq!(snapshot.phase, MemberPhase::Spawning);
}

#[test]
fn phase_updates_are_recorded_and_unknown_sessions_are_ignored() {
    let progress = TeamProgress::new();
    progress.track(session());
    let before = progress.snapshot(&session()).unwrap().last_progress;

    std::thread::sleep(std::time::Duration::from_millis(2));
    progress.phase(&session(), MemberPhase::ToolRunning);
    let after = progress.snapshot(&session()).unwrap();
    assert_eq!(after.phase, MemberPhase::ToolRunning);
    assert!(after.last_progress > before);

    progress.phase(&SessionId::from("not-a-member"), MemberPhase::Crashed);
    assert!(
        progress
            .snapshot(&SessionId::from("not-a-member"))
            .is_none()
    );
}

#[test]
fn forgetting_a_member_is_idempotent() {
    let progress = TeamProgress::new();
    progress.track(session());
    progress.forget(&session());
    assert!(progress.snapshot(&session()).is_none());
    progress.forget(&session());
}
