//! `ReactiveSessions` 的单元测试：处理中标记随凭证存续、压缩停滞持续到失败序列结束，以及
//! 模型请求成功与状态删除后的重置。

use std::sync::Mutex;

use super::*;
use core_contracts::SessionId;

fn session() -> SessionId {
    SessionId::from("s")
}

/// 以 `run_id` 进入一次续推处理，返回本失败序列内是否允许 LLM 压缩。
fn compaction_allowed(sessions: &Mutex<ReactiveSessions>, run_id: &str) -> bool {
    let step = begin_step(sessions, &session(), run_id).expect("admitted");
    let allowed = step.compaction_allowed();
    drop(step);
    allowed
}

/// UT for 处理中标记：凭证存活期间同一会话不能再次进入，丢弃后恢复。
#[test]
fn step_holds_the_session_busy_until_dropped() {
    let sessions = Mutex::new(ReactiveSessions::default());
    let step = begin_step(&sessions, &session(), "r1").expect("first step is admitted");

    assert!(begin_step(&sessions, &session(), "r1").is_none());
    drop(step);

    assert!(begin_step(&sessions, &session(), "r1").is_some());
}

/// UT for 压缩停滞：标记之后同一失败序列内不再允许压缩，新运行重新允许。
#[test]
fn stalled_compaction_stays_stalled_for_the_streak() {
    let sessions = Mutex::new(ReactiveSessions::default());
    let step = begin_step(&sessions, &session(), "r1").expect("admitted");
    step.mark_compaction_stalled();
    drop(step);
    assert!(!compaction_allowed(&sessions, "r1"));

    assert!(compaction_allowed(&sessions, "r2"));
}

/// UT for 成功请求重置：模型请求成功后压缩停滞与裁剪档位都清零。
#[test]
fn successful_model_request_restarts_the_streak() {
    let sessions = Mutex::new(ReactiveSessions::default());
    let step = begin_step(&sessions, &session(), "r1").expect("admitted");
    step.mark_compaction_stalled();
    drop(step);
    sessions.lock().unwrap().record_progress(&session());
    let step = begin_step(&sessions, &session(), "r1").expect("admitted");

    assert!(step.compaction_allowed());
}

/// UT for 状态删除：删除后同一运行重新获得完整的恢复机会。
#[test]
fn removal_clears_the_streak() {
    let sessions = Mutex::new(ReactiveSessions::default());
    let step = begin_step(&sessions, &session(), "r1").expect("admitted");
    step.mark_compaction_stalled();
    drop(step);
    sessions.lock().unwrap().remove(&session());

    assert!(
        begin_step(&sessions, &session(), "r1")
            .expect("admitted")
            .compaction_allowed()
    );
}

/// UT for 状态删除：凭证在其后被丢弃时不重建状态。
#[test]
fn dropping_a_step_after_removal_does_not_resurrect_state() {
    let sessions = Mutex::new(ReactiveSessions::default());
    let step = begin_step(&sessions, &session(), "r1").expect("admitted");

    sessions.lock().unwrap().remove(&session());
    drop(step);

    assert!(sessions.lock().unwrap().sessions.is_empty());
}
