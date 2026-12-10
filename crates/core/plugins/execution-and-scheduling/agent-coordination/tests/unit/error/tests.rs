//! `error.rs` 的映射行为：每个上游枚举落到最接近的 `AgentCoordinationError` 变体。
//!
//! 这些用例直接驱动私有的映射函数，因此通过 `src/error.rs` 里的 `#[cfg(test)]` + `#[path]`
//! 入口挂进 lib 测试目标。

use super::*;
use agent_coordination_contracts::AgentCoordinationError;

#[test]
fn a_payloadless_runtime_error_maps_to_the_runtime_family() {
    // `AgentError` 取不回会话标识，因此 `SessionNotFound` 与其余无载荷变体一样落 `Runtime`。
    assert_eq!(
        agent_error(AgentError::SessionNotFound),
        AgentCoordinationError::Runtime {
            detail: "agent.runtime.session_not_found".into(),
        }
    );
}

#[test]
fn a_new_runtime_variant_falls_back_to_its_stable_code() {
    // 通配分支是有意的：上游 `code()` 才是契约。
    assert_eq!(
        agent_error(AgentError::InstanceLimit),
        AgentCoordinationError::Runtime {
            detail: "agent.runtime.instance_limit".into(),
        }
    );
}

#[test]
fn a_cancelled_before_start_runtime_error_maps_to_cancelled() {
    assert_eq!(
        agent_error(AgentError::CancelledBeforeStart),
        AgentCoordinationError::Cancelled
    );
}

#[test]
fn a_missing_session_names_the_session_in_the_error() {
    let session = SessionId::from("session-1");
    assert_eq!(
        session_error(&session, SessionError::NotFound),
        AgentCoordinationError::SessionNotFound {
            session_id: "session-1".into(),
        }
    );
    assert_eq!(
        fork_error(&session, ForkError::SessionNotFound),
        AgentCoordinationError::SessionNotFound {
            session_id: "session-1".into(),
        }
    );
}

#[test]
fn an_unusable_capability_degrades_to_background_unavailable() {
    assert_eq!(
        task_error(TaskError::Unavailable),
        AgentCoordinationError::BackgroundUnavailable
    );
    // trait 的缺省实现就是“宿主没有分叉能力”，与任务运行时缺席是同一类信号。
    assert_eq!(
        fork_error(&SessionId::from("session-1"), ForkError::Unsupported),
        AgentCoordinationError::BackgroundUnavailable
    );
}

#[test]
fn a_failed_fork_is_a_real_failure_not_a_capability_gap() {
    // `BackgroundUnavailable` 表示“宿主没有这项能力”；分叉能力在场却分叉失败是真实失败，
    // 不能让调用方以为换个形态就能绕过。`detail` 保留上游原因，桩与真实故障因此可区分。
    let session = SessionId::from("session-1");
    assert_eq!(
        fork_error(
            &session,
            ForkError::Persistence("session forking is not implemented".into()),
        ),
        AgentCoordinationError::Internal {
            detail: "session forking is unavailable: session forking is not implemented".into(),
        }
    );
}

#[test]
fn caller_fixable_input_errors_have_no_dedicated_variant_yet() {
    // 已知契约缺口：`AgentCoordinationError` 还没有「调用方可修正的入参错误」变体，
    // 因此 `SessionError::InvalidInput` 与 `ForkError::{AnchorNotFound, InvalidInput}`
    // 暂时落 `Internal`。补上该变体后改这里的断言。
    let session = SessionId::from("session-1");
    for mapped in [
        session_error(&session, SessionError::InvalidInput("bad request".into())),
        fork_error(&session, ForkError::AnchorNotFound),
        fork_error(&session, ForkError::InvalidInput("bad request".into())),
    ] {
        assert!(matches!(mapped, AgentCoordinationError::Internal { .. }));
    }
}
