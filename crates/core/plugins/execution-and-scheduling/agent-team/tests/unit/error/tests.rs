//! `error.rs` 的映射行为：每个上游枚举落到最接近的 `AgentTeamError` 变体。
//!
//! 这些用例直接驱动私有的映射函数，因此通过 `src/error.rs` 里的 `#[cfg(test)]` + `#[path]`
//! 入口挂进 lib 测试目标。
//!
//! 拆分备注（2026-12-16）：`ForkError` 的映射（`fork_error`）随 `subagent` 插件的继承型
//! fork 迁移；本插件没有会话分叉调用方。

use super::*;
use agent_team_contracts::AgentTeamError;

#[test]
fn a_payloadless_runtime_error_maps_to_the_runtime_family() {
    // `AgentError` 取不回会话标识，因此 `SessionNotFound` 与其余无载荷变体一样落 `Runtime`。
    assert_eq!(
        agent_error(AgentError::SessionNotFound),
        AgentTeamError::Runtime {
            detail: "agent.runtime.session_not_found".into(),
        }
    );
}

#[test]
fn a_capacity_rejection_keeps_its_own_variant() {
    // 容量拒绝要走到固定的“别重试”文案，因此不能落进通用 `Runtime`：`Runtime` 的码只会
    // 让模型看到「the agent run failed」，无法判断重试是否还有意义。
    assert_eq!(
        agent_error(AgentError::InstanceLimit),
        AgentTeamError::InstanceLimit
    );
    assert_eq!(
        agent_error(AgentError::InstanceLimit).code(),
        "instance_limit"
    );
}

#[test]
fn a_new_runtime_variant_falls_back_to_its_stable_code() {
    // 通配分支是有意的：上游 `code()` 才是契约。
    assert_eq!(
        agent_error(AgentError::WorkerFaulted),
        AgentTeamError::Runtime {
            detail: "agent.runtime.worker_faulted".into(),
        }
    );
}

#[test]
fn a_cancelled_before_start_runtime_error_maps_to_cancelled() {
    assert_eq!(
        agent_error(AgentError::CancelledBeforeStart),
        AgentTeamError::Cancelled
    );
}

#[test]
fn a_missing_session_names_the_session_in_the_error() {
    let session = SessionId::from("session-1");
    assert_eq!(
        session_error(&session, SessionError::NotFound),
        AgentTeamError::SessionNotFound {
            session_id: "session-1".into(),
        }
    );
}

#[test]
fn an_unusable_capability_degrades_to_background_unavailable() {
    assert_eq!(
        task_error(TaskError::Unavailable),
        AgentTeamError::BackgroundUnavailable
    );
}

#[test]
fn caller_fixable_input_errors_have_no_dedicated_variant_yet() {
    // 已知契约缺口：`AgentTeamError` 还没有「调用方可修正的入参错误」变体，
    // 因此 `SessionError::InvalidInput` 暂时落 `Internal`。补上该变体后改这里的断言。
    let session = SessionId::from("session-1");
    assert!(matches!(
        session_error(&session, SessionError::InvalidInput("bad request".into())),
        AgentTeamError::Internal { .. }
    ));
}
