//! `AgentCoordinationError` 的对外文案与稳定错误码。
//!
//! 文案说明“哪件事失败了”，错误码是 `snake_case` 的稳定标识，供工具错误载荷使用；
//! 两者都不得随实现调整而漂移。错误码按变体逐一钉在表里：新增变体时表也必须有
//! 对应的一行，唯一性与格式检查覆盖表内全部变体。

use agent_coordination_contracts::AgentCoordinationError;

/// 每个变体给出一个代表值，以及与之一一对应的稳定错误码。
///
/// 表必须覆盖全部变体。枚举标记了 `#[non_exhaustive]`，测试里无法用穷尽匹配
/// 让编译器提醒漏项，因此由 [`the_error_table_covers_every_variant`] 固定条数。
fn every_variant_with_code() -> Vec<(AgentCoordinationError, &'static str)> {
    vec![
        (
            AgentCoordinationError::MissingField {
                field: "prompt".into(),
            },
            "missing_field",
        ),
        (
            AgentCoordinationError::AgentTypeNotFound {
                agent_type: "reviewer".into(),
            },
            "agent_type_not_found",
        ),
        (
            AgentCoordinationError::AgentModeNotSubagent {
                agent_type: "lead-only".into(),
            },
            "agent_mode_not_subagent",
        ),
        (
            AgentCoordinationError::CatalogueUnavailable {
                detail: "catalogue disabled".into(),
            },
            "catalogue_unavailable",
        ),
        (
            AgentCoordinationError::NestedDepthExceeded { depth: 6, limit: 5 },
            "nested_depth_exceeded",
        ),
        (
            AgentCoordinationError::ConcurrencyExceeded {
                running: 10,
                limit: 10,
            },
            "concurrency_exceeded",
        ),
        (
            AgentCoordinationError::NestedAsyncSubagentNotAllowed,
            "nested_async_subagent_not_allowed",
        ),
        (
            AgentCoordinationError::BackgroundUnavailable,
            "background_unavailable",
        ),
        (
            AgentCoordinationError::InheritForkNotInteractive,
            "inherit_fork_not_interactive",
        ),
        (
            AgentCoordinationError::SessionNotFound {
                session_id: "sess-1".into(),
            },
            "session_not_found",
        ),
        (
            AgentCoordinationError::AgentNotFound {
                agent_id: "agent-1".into(),
            },
            "agent_not_found",
        ),
        (
            AgentCoordinationError::SessionRecordMissing {
                agent_id: "gone".into(),
            },
            "session_record_missing",
        ),
        (
            AgentCoordinationError::NotOwner {
                agent_id: "agent-1".into(),
            },
            "not_owner",
        ),
        (
            AgentCoordinationError::TeamNotFound {
                team_name: "alpha".into(),
            },
            "team_not_found",
        ),
        (
            AgentCoordinationError::TeamExists {
                team_name: "alpha".into(),
            },
            "team_exists",
        ),
        (
            AgentCoordinationError::MembersStillActive {
                team_name: "alpha".into(),
                active_members: vec!["bob".into(), "carol".into()],
            },
            "members_still_active",
        ),
        (
            AgentCoordinationError::MemberNotFound {
                team_name: "alpha".into(),
                member_name: "bob".into(),
            },
            "member_not_found",
        ),
        (
            AgentCoordinationError::MemberExists {
                member_name: "bob".into(),
            },
            "member_exists",
        ),
        (AgentCoordinationError::FeatureDisabled, "feature_disabled"),
        (
            AgentCoordinationError::Archive {
                detail: "disk full".into(),
            },
            "archive",
        ),
        (
            AgentCoordinationError::ArchiveCorrupt {
                team_name: "alpha".into(),
            },
            "archive_corrupt",
        ),
        (
            AgentCoordinationError::MailboxWriteFailed {
                detail: "version conflict".into(),
            },
            "mailbox_write_failed",
        ),
        (
            AgentCoordinationError::MailboxRead {
                detail: "unreadable".into(),
            },
            "mailbox_read",
        ),
        (
            AgentCoordinationError::InvalidMode {
                mode: "parallel".into(),
            },
            "invalid_mode",
        ),
        (
            AgentCoordinationError::UnsupportedRuntime {
                location: "tmux".into(),
                hint: None,
            },
            "unsupported_runtime",
        ),
        (
            AgentCoordinationError::Meta {
                detail: "not active".into(),
            },
            "meta",
        ),
        (
            AgentCoordinationError::Runtime {
                detail: "disposed".into(),
            },
            "runtime",
        ),
        (
            AgentCoordinationError::Task {
                detail: "rejected".into(),
            },
            "task",
        ),
        (
            AgentCoordinationError::ModelAliasUnresolved {
                alias: "smallModel".into(),
                detail: "model is not available".into(),
            },
            "model_alias_unresolved",
        ),
        (
            AgentCoordinationError::ApprovalUnavailable,
            "approval_unavailable",
        ),
        (AgentCoordinationError::Cancelled, "cancelled"),
        (
            AgentCoordinationError::Internal {
                detail: "unexpected".into(),
            },
            "internal",
        ),
    ]
}

#[test]
fn an_unknown_agent_type_names_the_type_that_was_missing() {
    let error = AgentCoordinationError::AgentTypeNotFound {
        agent_type: "reviewer".into(),
    };

    assert_eq!(error.to_string(), "agent type reviewer was not found");
}

#[test]
fn a_depth_violation_names_the_depth_and_its_limit() {
    let error = AgentCoordinationError::NestedDepthExceeded { depth: 6, limit: 5 };

    assert_eq!(
        error.to_string(),
        "nested agent depth 6 exceeds the limit 5"
    );
}

#[test]
fn a_mailbox_failure_keeps_the_upstream_detail() {
    let error = AgentCoordinationError::MailboxWriteFailed {
        detail: "version conflict".into(),
    };

    assert_eq!(
        error.to_string(),
        "the mailbox write failed: version conflict"
    );
}

#[test]
fn the_error_table_covers_every_variant() {
    assert_eq!(
        every_variant_with_code().len(),
        32,
        "the table must list every variant once"
    );
}

#[test]
fn every_variant_reports_the_code_from_the_error_table() {
    for (error, expected) in every_variant_with_code() {
        assert_eq!(error.code(), expected, "wrong code for {error:?}");
    }
}

#[test]
fn every_variant_reports_a_unique_snake_case_code() {
    let mut codes: Vec<&'static str> = Vec::new();
    for (error, expected) in every_variant_with_code() {
        let code = error.code();
        assert!(!code.is_empty(), "empty code for {error:?}");
        assert!(
            code.chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_'),
            "code {code} is not snake_case"
        );
        assert!(
            !code.starts_with('_') && !code.ends_with('_'),
            "code {code} has a dangling underscore"
        );
        assert!(!code.contains("__"), "code {code} repeats an underscore");
        assert_eq!(
            code, expected,
            "code drifted from the error table for {error:?}"
        );
        codes.push(code);
    }

    let mut sorted = codes.clone();
    sorted.sort_unstable();
    sorted.dedup();
    assert_eq!(
        sorted.len(),
        codes.len(),
        "duplicate error codes: {codes:?}"
    );
}

#[test]
fn every_variant_renders_a_non_empty_message() {
    for (error, _) in every_variant_with_code() {
        assert!(!error.to_string().is_empty(), "empty message for {error:?}");
    }
}
