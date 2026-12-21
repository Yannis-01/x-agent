//! `ArchiveLayer` 的纯函数与路径布局：冲突合并、版本推进、时间戳、可重试判定。
//!
//! 这些用例不需要上游服务，因此用 `super::*` 直接测私有辅助函数；入口见
//! `src/team/archive.rs` 里的 `#[cfg(test)] #[path]`。端到端行为（读、写、删、列）在
//! `tests/team_archive.rs`。

use std::path::PathBuf;

use chrono::{TimeZone, Utc};

use super::*;
use crate::team::types::TeamPaths;

/// 一份最小档案：只有标识、名字、版本与一个可选成员名。
fn manifest(team_id: &str, name: &str, revision: u64, member_name: Option<&str>) -> TeamManifest {
    let stamp = Utc.with_ymd_and_hms(2026, 1, 2, 3, 4, 5).unwrap();
    TeamManifest {
        team_id: team_id.to_owned(),
        name: name.to_owned(),
        description: Some(format!("{name} description")),
        created_at: stamp,
        updated_at: stamp,
        leader_id: "leader".into(),
        leader_session: Some("leader-session".into()),
        allowed_paths: vec![format!("/work/{name}")],
        hidden_terminal_pages: vec![format!("page-{name}")],
        teammate_default_model: None,
        teammate_backend: agent_team_contracts::team::TeamBackend::InProcess,
        revision,
        members: member_name.map(member).into_iter().collect(),
    }
}

/// 一个成员：只关心名字。
pub(super) fn member(name: &str) -> agent_team_contracts::team::Member {
    let stamp = Utc.with_ymd_and_hms(2026, 1, 2, 3, 4, 5).unwrap();
    agent_team_contracts::team::Member {
        member_id: format!("member-id-{name}"),
        name: name.to_owned(),
        member_agent_id: name.into(),
        agent_type: None,
        backend: agent_team_contracts::team::TeamBackend::InProcess,
        cwd: PathBuf::from("/work"),
        initial_task: None,
        model: None,
        color: None,
        force_plan: false,
        status: agent_team_contracts::team::MemberStatus::Idle,
        permission_mode: None,
        joined_at: stamp,
        updated_at: stamp,
        task_id: None,
        pre_plan_mode: None,
    }
}

#[test]
fn the_team_layout_is_root_manifest_and_mailbox_shards() {
    let paths = TeamPaths::new(PathBuf::from("/teams"));
    assert_eq!(paths.root(), std::path::Path::new("/teams"));
    assert_eq!(paths.team_dir("alpha"), PathBuf::from("/teams/alpha"));
    assert_eq!(
        paths.manifest_path("alpha"),
        PathBuf::from("/teams/alpha/team.json")
    );
    assert_eq!(
        paths.mailbox_dir("alpha", "explorer"),
        PathBuf::from("/teams/alpha/mailbox/explorer")
    );
    assert_eq!(
        paths.shard_path("alpha", "explorer", "leader"),
        PathBuf::from("/teams/alpha/mailbox/explorer/leader.jsonl")
    );
}

#[test]
#[should_panic(expected = "a sender name must be one nonempty path segment")]
fn a_sender_name_with_a_parent_segment_is_rejected() {
    // 分片路径是唯一允许拼 `<sender>.jsonl` 的地方：带 `..` 的发送者名必须在开发构建里立刻炸掉，
    // 而不是在发布构建里写出一个邮箱目录之外的文件。
    let paths = TeamPaths::new(PathBuf::from("/teams"));
    let _ = paths.shard_path("alpha", "explorer", "../../escape");
}

#[test]
#[should_panic(expected = "a recipient name must be one nonempty path segment")]
fn a_recipient_name_with_a_separator_is_rejected() {
    let paths = TeamPaths::new(PathBuf::from("/teams"));
    let _ = paths.mailbox_dir("alpha", "explorer/../other");
}

#[test]
fn a_conflicting_save_adopts_the_disk_members_and_bumps_the_revision() {
    let current = manifest("disk-team", "alpha", 4, Some("on-disk"));
    let desired = manifest("caller-team", "renamed", 2, Some("from-caller"));

    let merged = merge_manifest(desired, &current);

    // 磁盘优先的字段：来历与成员表。
    assert_eq!(merged.team_id, "disk-team");
    assert_eq!(merged.created_at, current.created_at);
    assert_eq!(merged.leader_id, current.leader_id);
    assert_eq!(merged.leader_session, current.leader_session);
    assert_eq!(
        merged
            .members
            .iter()
            .map(|member| member.name.as_str())
            .collect::<Vec<_>>(),
        vec!["on-disk"]
    );
    // 调用方仍然决定名字、描述、白名单与隐藏页。
    assert_eq!(merged.name, "renamed");
    assert_eq!(merged.description.as_deref(), Some("renamed description"));
    assert_eq!(merged.allowed_paths, vec!["/work/renamed".to_owned()]);
    assert_eq!(
        merged.hidden_terminal_pages,
        vec!["page-renamed".to_owned()]
    );
    // 版本在磁盘基础上加一。
    assert_eq!(merged.revision, 5);
}

#[test]
fn a_current_revision_save_keeps_the_callers_members_and_only_bumps_the_revision() {
    let current = manifest("team", "alpha", 7, Some("on-disk"));
    let desired = manifest("team", "alpha", 7, Some("added-by-caller"));

    let advanced = advance(desired, current.revision);

    assert_eq!(
        advanced
            .members
            .iter()
            .map(|member| member.name.as_str())
            .collect::<Vec<_>>(),
        vec!["added-by-caller"],
        "a caller on the current revision is authoritative about its members"
    );
    assert_eq!(advanced.revision, 8);
}

#[test]
fn stamping_a_manifest_refreshes_the_update_time() {
    let original = manifest("team", "alpha", 3, None);
    let before = Utc::now();

    let stored = stamped(original.clone());

    assert_eq!(stored.updated_at, before.max(stored.updated_at));
    assert!(
        stored.updated_at >= before,
        "the write time is taken at publication"
    );
    assert_eq!(
        stored.revision, original.revision,
        "stamping does not touch the revision"
    );
    assert_eq!(stored.created_at, original.created_at);
}

#[test]
fn only_version_and_creation_conflicts_are_retried() {
    let conflict = |code| FsError::new(code, "scripted");
    assert!(retryable(&conflict(FsErrorCode::StaleVersion)));
    assert!(retryable(&conflict(FsErrorCode::AlreadyExists)));
    assert!(!retryable(&conflict(FsErrorCode::IoError)));
    assert!(!retryable(&conflict(FsErrorCode::PermissionDenied)));
    assert!(!retryable(&conflict(FsErrorCode::Aborted)));
}

#[test]
fn a_missing_directory_is_not_a_failure() {
    let code = |code| FsError::new(code, "scripted");
    assert!(directory_missing(&code(FsErrorCode::NotFound)));
    assert!(directory_missing(&code(FsErrorCode::NotDirectory)));
    assert!(!directory_missing(&code(FsErrorCode::PermissionDenied)));
}

#[test]
fn a_directory_failure_is_reported_without_a_path() {
    let error = directory_error(&std::io::Error::from(std::io::ErrorKind::PermissionDenied));

    let AgentTeamError::Archive { detail } = error else {
        panic!("creating the team directory maps to the archive variant");
    };
    assert!(
        detail.contains("PermissionDenied"),
        "the OS error kind stays diagnosable: {detail}"
    );
    assert!(
        !detail.contains('/') && !detail.contains('\\'),
        "no local path leaks into the detail: {detail}"
    );
}

#[test]
fn a_serialised_archive_round_trips() {
    let original = manifest("team", "alpha", 2, Some("explorer"));

    let text = serialise(&original).expect("the archive serialises");
    let parsed: TeamManifest = serde_json::from_str(&text).expect("the archive parses back");

    assert_eq!(parsed, original);
}

#[test]
fn removing_a_team_directory_rejects_a_name_that_is_not_one_segment() {
    // 扫描结果里的团队名来自磁盘（别人写的目录名），而默认 `scan` 实现会把 `manifest.name` 直接
    // 交给 `remove_dir_all`。名字校验必须在**发布构建**同样生效，否则 `..` 会删掉团队根目录之外
    // 的东西。
    let paths = TeamPaths::new(PathBuf::from("/teams"));

    for bad in ["", ".", "..", "../escape", "nested/team", "nested\\team"] {
        let error = paths
            .remove_team_dir(bad)
            .expect_err("an unsafe team name is refused");
        assert_eq!(
            error.kind(),
            std::io::ErrorKind::InvalidInput,
            "the refusal is a caller error: {bad:?}"
        );
    }
}
