//! `error.rs` 的映射行为：每个上游枚举落到最接近的 `SubagentError` 变体。
//!
//! 这些用例直接驱动私有的映射函数，因此通过 `src/error.rs` 里的 `#[cfg(test)]` + `#[path]`
//! 入口挂进 lib 测试目标。

use super::*;
use subagent_contracts::SubagentError;

#[test]
fn a_payloadless_runtime_error_maps_to_the_runtime_family() {
    // `AgentError` 取不回会话标识，因此 `SessionNotFound` 与其余无载荷变体一样落 `Runtime`。
    assert_eq!(
        agent_error(AgentError::SessionNotFound),
        SubagentError::Runtime {
            detail: "agent.runtime.session_not_found".into(),
            // 上游码同时是可外传的原因：与 `detail` 同一取值，但一个只留进程内、一个可以出门。
            cause: Some("agent.runtime.session_not_found".into()),
        }
    );
}

#[test]
fn a_capacity_rejection_keeps_its_own_variant() {
    // 容量拒绝要走到固定的“别重试”文案，因此不能落进通用 `Runtime`：`Runtime` 的码只会
    // 让模型看到「the agent run failed」，无法判断重试是否还有意义。
    assert_eq!(
        agent_error(AgentError::InstanceLimit),
        SubagentError::InstanceLimit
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
        SubagentError::Runtime {
            detail: "agent.runtime.worker_faulted".into(),
            cause: Some("agent.runtime.worker_faulted".into()),
        }
    );
}

#[test]
fn session_and_task_failures_carry_a_shareable_code() {
    // 会话错误的 `detail` 是固定说明；原因码是另一套更精确的分类，可外传。
    assert_eq!(
        session_error(
            &SessionId::from("session-1"),
            SessionError::PersistenceDisabled
        ),
        SubagentError::Runtime {
            detail: "the session cannot be persisted in this host".into(),
            cause: Some("session.persistence_unavailable".into()),
        }
    );
    assert_eq!(
        task_error(TaskError::QuotaExhausted),
        SubagentError::Task {
            detail: "the task quota is exhausted".into(),
            cause: Some("task.quota_exhausted".into()),
        }
    );
}

#[test]
fn a_cancelled_before_start_runtime_error_maps_to_cancelled() {
    assert_eq!(
        agent_error(AgentError::CancelledBeforeStart),
        SubagentError::Cancelled
    );
}

#[test]
fn a_missing_session_names_the_session_in_the_error() {
    let session = SessionId::from("session-1");
    assert_eq!(
        session_error(&session, SessionError::NotFound),
        SubagentError::SessionNotFound {
            session_id: "session-1".into(),
        }
    );
    assert_eq!(
        fork_error(&session, ForkError::SessionNotFound),
        SubagentError::SessionNotFound {
            session_id: "session-1".into(),
        }
    );
}

#[test]
fn an_unusable_capability_degrades_to_background_unavailable() {
    assert_eq!(
        task_error(TaskError::Unavailable),
        SubagentError::BackgroundUnavailable
    );
    // trait 的缺省实现就是“宿主没有分叉能力”，与任务运行时缺席是同一类信号。
    assert_eq!(
        fork_error(&SessionId::from("session-1"), ForkError::Unsupported),
        SubagentError::BackgroundUnavailable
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
        SubagentError::Internal {
            detail: "session forking is unavailable: session forking is not implemented".into(),
        }
    );
}

#[test]
fn caller_fixable_input_errors_have_no_dedicated_variant_yet() {
    // 已知契约缺口：`SubagentError` 还没有「调用方可修正的入参错误」变体，
    // 因此 `SessionError::InvalidInput` 与 `ForkError::{AnchorNotFound, InvalidInput}`
    // 暂时落 `Internal`。补上该变体后改这里的断言。
    let session = SessionId::from("session-1");
    for mapped in [
        session_error(&session, SessionError::InvalidInput("bad request".into())),
        fork_error(&session, ForkError::AnchorNotFound),
        fork_error(&session, ForkError::InvalidInput("bad request".into())),
    ] {
        assert!(matches!(mapped, SubagentError::Internal { .. }));
    }
}
