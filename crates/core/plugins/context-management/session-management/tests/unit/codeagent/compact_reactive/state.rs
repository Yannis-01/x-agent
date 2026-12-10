//! `ReactiveState` 的单元测试：同一轮内不重复触发压缩的防循环状态与进行中标记。

use super::*;
use core_contracts::SessionId;

/// UT for 防循环状态：同一轮成功压缩后再次到达的询问不再触发。
///
/// # Brief
/// 以轮次 `t1` 触发并记录成功，再以 `t1` 判定，断言返回「不再触发」。
#[test]
fn same_turn_after_success_is_skipped() {
    let mut state = ReactiveState::default();
    assert!(state.should_trigger("t1"));
    state.begin();
    state.record_success("t1");

    assert!(!state.should_trigger("t1"));
}

/// UT for 防循环状态：新轮次恢复触发资格并清空旧记录。
///
/// # Brief
/// 以轮次 `t1` 记录成功，再以 `t2` 判定，断言返回「可以触发」；随后以 `t1` 判定仍可触发，
/// 说明旧记录已被清空。
#[test]
fn new_turn_resets_the_flag() {
    let mut state = ReactiveState::default();
    state.record_success("t1");

    assert!(state.should_trigger("t2"));
    assert!(state.should_trigger("t1"));
}

/// UT for 防循环状态：失败不占用本轮的触发资格。
///
/// # Brief
/// 以轮次 `t1` 触发后记录失败，再以 `t1` 判定，断言返回「可以触发」。
#[test]
fn failure_does_not_set_the_flag() {
    let mut state = ReactiveState::default();
    assert!(state.should_trigger("t1"));
    state.begin();
    state.record_failure();

    assert!(state.should_trigger("t1"));
}

/// UT for 状态清理：轮次结束或会话关闭后，原轮次恢复触发资格。
///
/// # Brief
/// 以轮次 `t1` 触发并记录成功，删除该会话的状态，再以 `t1` 判定，断言返回「可以触发」。
#[test]
fn turn_end_clears_the_flag() {
    let mut sessions = ReactiveSessions::default();
    let session_id = SessionId::from("s");
    assert!(sessions.begin(&session_id, "t1"));
    sessions.finish(&session_id, "t1", true);
    assert!(!sessions.begin(&session_id, "t1"));

    sessions.remove(&session_id);

    assert!(sessions.begin(&session_id, "t1"));
}

/// UT for 状态清理：会话已无记录时删除不做任何事。
///
/// # Brief
/// 对没有记录的会话调用删除，断言不 panic 且之后仍可触发。
#[test]
fn removing_an_unknown_session_is_a_no_op() {
    let mut sessions = ReactiveSessions::default();
    let session_id = SessionId::from("s");

    sessions.remove(&session_id);

    assert!(sessions.begin(&session_id, "t1"));
}

/// UT for 状态清理：状态已清理后，在途压缩的结果不会把它复活。
///
/// # Brief
/// 以轮次 `t1` 触发后删除状态，再记录成功，断言以 `t1` 判定仍返回「可以触发」。
#[test]
fn finishing_after_cleanup_does_not_resurrect_state() {
    let mut sessions = ReactiveSessions::default();
    let session_id = SessionId::from("s");
    assert!(sessions.begin(&session_id, "t1"));
    sessions.remove(&session_id);

    sessions.finish(&session_id, "t1", true);

    assert!(sessions.begin(&session_id, "t1"));
}

/// UT for 进行中标记：压缩尚未返回时不重复触发。
///
/// # Brief
/// 触发压缩后不记录结果，再次以同一轮次判定，断言返回「不再触发」。
#[test]
fn in_flight_compaction_blocks_a_second_trigger() {
    let mut state = ReactiveState::default();
    assert!(state.should_trigger("t1"));
    state.begin();

    assert!(!state.should_trigger("t1"));
}

/// UT for 进行中标记：中止结束后恢复触发资格。
///
/// # Brief
/// 触发压缩后记录中止（按失败处理），再以同一轮次判定，断言返回「可以触发」。
#[test]
fn aborted_compaction_releases_the_in_flight_flag() {
    let mut state = ReactiveState::default();
    state.begin();
    state.record_failure();

    assert!(state.should_trigger("t1"));
}
