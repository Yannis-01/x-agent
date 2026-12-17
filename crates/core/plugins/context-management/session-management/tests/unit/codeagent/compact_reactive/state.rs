//! `ReactiveSessions` 的单元测试：处理中标记随凭证存续、超限计数在同一失败序列内递增，
//! 模型请求成功、运行变化与状态删除后重新计数。

use std::sync::Mutex;

use super::*;
use core_contracts::SessionId;

fn session() -> SessionId {
    SessionId::from("s")
}

/// 以 `run_id` 进入一次续推处理，返回这次处理是本失败序列里的第几次超限。
fn attempt(sessions: &Mutex<ReactiveSessions>, run_id: &str) -> u32 {
    let step = begin_step(sessions, &session(), run_id).expect("admitted");
    let attempt = step.attempt();
    drop(step);
    attempt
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
/// UT for 超限计数：同一失败序列里每次处理递增，日志据此标注第几次超限。
#[test]
fn attempts_count_the_handlings_of_one_streak() {
    let sessions = Mutex::new(ReactiveSessions::default());

    assert_eq!(attempt(&sessions, "r1"), 1_u32);
    assert_eq!(attempt(&sessions, "r1"), 2_u32);
    assert_eq!(attempt(&sessions, "r1"), 3_u32);
}

/// UT for 运行变化：新的运行从第 1 次重新计数。
#[test]
fn a_new_run_starts_counting_from_one() {
    let sessions = Mutex::new(ReactiveSessions::default());

    assert_eq!(attempt(&sessions, "r1"), 1_u32);
    assert_eq!(attempt(&sessions, "r1"), 2_u32);
    assert_eq!(attempt(&sessions, "r2"), 1_u32);
}

/// UT for 模型请求成功：失败序列结束，之后的超限从第 1 次重新计数。
#[test]
fn successful_model_request_restarts_the_counting() {
    let sessions = Mutex::new(ReactiveSessions::default());
    assert_eq!(attempt(&sessions, "r1"), 1_u32);
    assert_eq!(attempt(&sessions, "r1"), 2_u32);

    sessions.lock().unwrap().record_progress(&session());

    assert_eq!(attempt(&sessions, "r1"), 1_u32);
}

/// UT for 状态删除：删除该会话的状态后重新计数。
#[test]
fn removal_clears_the_counting() {
    let sessions = Mutex::new(ReactiveSessions::default());
    assert_eq!(attempt(&sessions, "r1"), 1_u32);
    assert_eq!(attempt(&sessions, "r1"), 2_u32);

    sessions.lock().unwrap().remove(&session());

    assert_eq!(attempt(&sessions, "r1"), 1_u32);
}

#[test]
fn dropping_a_step_after_removal_does_not_resurrect_state() {
    let sessions = Mutex::new(ReactiveSessions::default());
    let step = begin_step(&sessions, &session(), "r1").expect("admitted");

    sessions.lock().unwrap().remove(&session());
    drop(step);

    assert!(sessions.lock().unwrap().sessions.is_empty());
}
