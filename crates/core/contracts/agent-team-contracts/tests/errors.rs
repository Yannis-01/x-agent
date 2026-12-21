//! [`AgentTeamError`] 的稳定错误码。

use agent_team_contracts::AgentTeamError;

#[test]
fn codes_are_stable() {
    assert_eq!(
        AgentTeamError::MissingField {
            field: "team_name".to_owned()
        }
        .code(),
        "missing_field"
    );
    assert_eq!(
        AgentTeamError::NotOwner {
            agent_id: "a".to_owned()
        }
        .code(),
        "not_owner"
    );
    assert_eq!(
        AgentTeamError::TeamNotFound {
            team_name: "t".to_owned()
        }
        .code(),
        "team_not_found"
    );
    assert_eq!(
        AgentTeamError::TeamExists {
            team_name: "t".to_owned()
        }
        .code(),
        "team_exists"
    );
    assert_eq!(
        AgentTeamError::MembersStillActive {
            team_name: "t".to_owned(),
            active_members: vec!["m".to_owned()]
        }
        .code(),
        "members_still_active"
    );
    assert_eq!(
        AgentTeamError::MemberNotFound {
            team_name: "t".to_owned(),
            member_name: "m".to_owned()
        }
        .code(),
        "member_not_found"
    );
    assert_eq!(
        AgentTeamError::MemberExists {
            member_name: "m".to_owned()
        }
        .code(),
        "member_exists"
    );
    assert_eq!(
        AgentTeamError::SessionNotFound {
            session_id: "s".to_owned()
        }
        .code(),
        "session_not_found"
    );
    assert_eq!(
        AgentTeamError::AgentNotFound {
            agent_id: "a".to_owned()
        }
        .code(),
        "agent_not_found"
    );
    assert_eq!(
        AgentTeamError::BackgroundUnavailable.code(),
        "background_unavailable"
    );
    assert_eq!(
        AgentTeamError::InstanceLimit.code(),
        "instance_limit",
        "a capacity rejection has its own code, not the generic runtime one"
    );
    assert_eq!(AgentTeamError::FeatureDisabled.code(), "feature_disabled");
    assert_eq!(
        AgentTeamError::Archive {
            detail: "upstream".to_owned()
        }
        .code(),
        "archive"
    );
    assert_eq!(
        AgentTeamError::ArchiveCorrupt {
            team_name: "t".to_owned()
        }
        .code(),
        "archive_corrupt"
    );
    assert_eq!(
        AgentTeamError::MailboxWriteFailed {
            detail: "upstream".to_owned()
        }
        .code(),
        "mailbox_write_failed"
    );
    assert_eq!(
        AgentTeamError::MailboxRead {
            detail: "upstream".to_owned()
        }
        .code(),
        "mailbox_read"
    );
    assert_eq!(
        AgentTeamError::InvalidMode {
            mode: "acceptEdits".to_owned()
        }
        .code(),
        "invalid_mode"
    );
    assert_eq!(
        AgentTeamError::UnsupportedRuntime {
            location: "tmux".to_owned(),
            hint: None
        }
        .code(),
        "unsupported_runtime"
    );
    assert_eq!(
        AgentTeamError::Meta {
            detail: "upstream".to_owned()
        }
        .code(),
        "meta"
    );
    assert_eq!(
        AgentTeamError::Runtime {
            detail: "upstream".to_owned()
        }
        .code(),
        "runtime"
    );
    assert_eq!(
        AgentTeamError::Task {
            detail: "upstream".to_owned()
        }
        .code(),
        "task"
    );
    assert_eq!(
        AgentTeamError::ApprovalUnavailable.code(),
        "approval_unavailable"
    );
    assert_eq!(AgentTeamError::Cancelled.code(), "cancelled");
    assert_eq!(
        AgentTeamError::Internal {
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
        AgentTeamError::FeatureDisabled.to_string(),
        "the team feature is disabled"
    );
    assert_eq!(
        AgentTeamError::Cancelled.to_string(),
        "the operation was cancelled"
    );
    // `UnsupportedRuntime.hint` 只用于展示，不进 Display：稳定文案不随本机事实变化。
    let unsupported = AgentTeamError::UnsupportedRuntime {
        location: "tmux".to_owned(),
        hint: Some("install tmux".to_owned()),
    };
    assert_eq!(
        unsupported.to_string(),
        "runtime location tmux is not supported"
    );
    assert_eq!(unsupported.code(), "unsupported_runtime");
}
