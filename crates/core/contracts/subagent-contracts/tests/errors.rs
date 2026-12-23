//! [`SubagentError`] 的稳定错误码。

use subagent_contracts::SubagentError;

#[test]
fn codes_are_stable() {
    assert_eq!(
        SubagentError::MissingField {
            field: "prompt".to_owned()
        }
        .code(),
        "missing_field"
    );
    assert_eq!(
        SubagentError::AgentTypeNotFound {
            agent_type: "explore".to_owned()
        }
        .code(),
        "agent_type_not_found"
    );
    assert_eq!(
        SubagentError::AgentModeNotSubagent {
            agent_type: "primary".to_owned()
        }
        .code(),
        "agent_mode_not_subagent"
    );
    assert_eq!(
        SubagentError::CatalogueUnavailable {
            detail: "upstream".to_owned()
        }
        .code(),
        "catalogue_unavailable"
    );
    assert_eq!(
        SubagentError::NestedDepthExceeded { depth: 6, limit: 5 }.code(),
        "nested_depth_exceeded"
    );
    assert_eq!(
        SubagentError::ConcurrencyExceeded {
            running: 11,
            limit: 10
        }
        .code(),
        "concurrency_exceeded"
    );
    assert_eq!(
        SubagentError::InstanceLimit.code(),
        "instance_limit",
        "a capacity rejection has its own code, not the generic runtime one"
    );
    assert_eq!(
        SubagentError::NestedAsyncSubagentNotAllowed.code(),
        "nested_async_subagent_not_allowed"
    );
    assert_eq!(
        SubagentError::SilentRequiresAsync.code(),
        "silent_requires_async"
    );
    assert_eq!(
        SubagentError::BackgroundUnavailable.code(),
        "background_unavailable"
    );
    assert_eq!(
        SubagentError::InheritForkNotInteractive.code(),
        "inherit_fork_not_interactive"
    );
    assert_eq!(
        SubagentError::SessionNotFound {
            session_id: "s".to_owned()
        }
        .code(),
        "session_not_found"
    );
    assert_eq!(
        SubagentError::AgentNotFound {
            agent_id: "a".to_owned()
        }
        .code(),
        "agent_not_found"
    );
    assert_eq!(
        SubagentError::SessionRecordMissing {
            agent_id: "a".to_owned()
        }
        .code(),
        "session_record_missing"
    );
    assert_eq!(
        SubagentError::NotOwner {
            agent_id: "a".to_owned()
        }
        .code(),
        "not_owner"
    );
    assert_eq!(
        SubagentError::ModelAliasUnresolved {
            alias: "smallModel".to_owned(),
            detail: "unresolved".to_owned()
        }
        .code(),
        "model_alias_unresolved"
    );
    assert_eq!(
        SubagentError::Meta {
            detail: "upstream".to_owned()
        }
        .code(),
        "meta"
    );
    assert_eq!(
        SubagentError::Runtime {
            detail: "upstream".to_owned(),
            cause: None,
        }
        .code(),
        "runtime"
    );
    assert_eq!(
        SubagentError::Task {
            detail: "upstream".to_owned(),
            cause: None,
        }
        .code(),
        "task"
    );
    assert_eq!(SubagentError::Cancelled.code(), "cancelled");
    assert_eq!(
        SubagentError::Internal {
            detail: "invariant".to_owned()
        }
        .code(),
        "internal"
    );
}

#[test]
fn display_messages_do_not_leak_detail_free_texts() {
    // 展示文案是固定句子：不带上游原文的变体不得把 detail 拼进可跨进程的句子。
    assert_eq!(
        SubagentError::NestedAsyncSubagentNotAllowed.to_string(),
        "nested agents may only dispatch synchronously"
    );
    assert_eq!(
        SubagentError::Cancelled.to_string(),
        "the operation was cancelled"
    );
    // 带 detail 的变体只在进程内展示，错误码才是跨进程口径。
    let leaked = SubagentError::Runtime {
        detail: "C:\\secret\\path".to_owned(),
        cause: Some("agent.runtime.session_create_failed".to_owned()),
    };
    assert_eq!(leaked.code(), "runtime");
    // 可外传的是原因码，不是原文：跨进程口径里没有路径，只有稳定标识。
    assert_eq!(leaked.cause(), Some("agent.runtime.session_create_failed"));
}

#[test]
fn only_the_upstream_failure_families_carry_a_cause() {
    // `runtime` 与 `task` 背后可能是完全不同的故障，需要原因码细分；其余变体本身就是结论。
    assert_eq!(
        SubagentError::Runtime {
            detail: "upstream".to_owned(),
            cause: Some("loop.ModelRequest/HandlerFailed".to_owned()),
        }
        .cause(),
        Some("loop.ModelRequest/HandlerFailed")
    );
    assert_eq!(
        SubagentError::Task {
            detail: "upstream".to_owned(),
            cause: Some("task.registration_refused".to_owned()),
        }
        .cause(),
        Some("task.registration_refused")
    );
    assert_eq!(
        SubagentError::AgentNotFound {
            agent_id: "a".to_owned()
        }
        .cause(),
        None
    );
    assert_eq!(SubagentError::Cancelled.cause(), None);
}
