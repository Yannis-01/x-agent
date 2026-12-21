//! 团队数据类型的线上形状：归属指针、结构化消息标签、分发送者游标与档案往返。
//!
//! 这几种形状是插件与消费方之间唯一的对齐点：归属指针的字段名决定 session-meta 能否
//! 被跨进程读回，`StructuredMessage` 的 `type` 标签决定消息箱的协议分流，游标必须按
//! 发送者分开存，否则一个成员的已读位置会顶掉另一个成员的。

use agent_team_contracts::team::{
    CompletionStatus, IdleReason, MailboxCursor, Member, MemberModel, MemberPhase, MemberStatus,
    MembershipPointer, PathCapability, SenderCursor, StructuredMessage, TeamBackend, TeamManifest,
    TeamRole,
};
use chrono::{TimeZone, Utc};
use core_contracts::{AgentId, SessionId};
use std::path::PathBuf;
use subagent_contracts::ports::TaskId;

#[test]
fn the_membership_pointer_has_six_keys() {
    let pointer = MembershipPointer {
        team_id: "team-1".into(),
        team_name: "refactor".into(),
        member_id: "member-1".into(),
        member_name: "explorer".into(),
        color: Some("blue".into()),
        role: TeamRole::Member,
    };
    let json = serde_json::to_value(&pointer).unwrap();
    let mut keys: Vec<String> = json.as_object().unwrap().keys().cloned().collect();
    keys.sort();
    assert_eq!(
        keys,
        [
            "color",
            "member_id",
            "member_name",
            "role",
            "team_id",
            "team_name"
        ]
        .map(str::to_string)
    );
    assert_eq!(json["role"], "member");
}

#[test]
fn structured_messages_are_tagged_by_type() {
    let message = StructuredMessage::CloseRequest {
        request_id: "req-1".into(),
        expires_at: None,
    };
    let json = serde_json::to_value(&message).unwrap();
    assert_eq!(json["type"], "close_request");
}

#[test]
fn mailbox_cursors_are_per_sender() {
    let leader_read_at = Utc.with_ymd_and_hms(2026, 12, 7, 9, 0, 0).unwrap();
    let planner_read_at = Utc.with_ymd_and_hms(2026, 12, 7, 10, 0, 0).unwrap();
    let cursor = MailboxCursor {
        revision: 3,
        cursors: [
            (
                "leader".to_string(),
                SenderCursor {
                    last_read_seq: 7,
                    read_at: leader_read_at,
                },
            ),
            (
                "planner".to_string(),
                SenderCursor {
                    last_read_seq: 2,
                    read_at: planner_read_at,
                },
            ),
        ]
        .into_iter()
        .collect(),
    };

    assert_eq!(cursor.cursors.len(), 2);
    assert_eq!(cursor.cursors["leader"].last_read_seq, 7);
    assert_eq!(cursor.cursors["planner"].last_read_seq, 2);
    assert_eq!(cursor.cursors["leader"].read_at, leader_read_at);
    assert_eq!(cursor.cursors["planner"].read_at, planner_read_at);
}

#[test]
fn a_team_manifest_round_trips_with_its_members() {
    let created_at = Utc.with_ymd_and_hms(2026, 12, 7, 9, 0, 0).unwrap();
    let member = Member {
        member_id: "member-1".into(),
        name: "explorer".into(),
        member_agent_id: AgentId::from("agent-1"),
        agent_type: Some("teammate".into()),
        backend: TeamBackend::InProcess,
        cwd: PathBuf::from("workspace"),
        initial_task: Some("map the crate".into()),
        model: None,
        color: Some("blue".into()),
        force_plan: false,
        status: MemberStatus::Running,
        permission_mode: None,
        joined_at: created_at,
        updated_at: created_at,
        task_id: Some(TaskId::new("task-1")),
        pre_plan_mode: Some("accept_edits".into()),
    };
    let manifest = TeamManifest {
        team_id: "team-1".into(),
        name: "refactor".into(),
        description: Some("split the contract crate".into()),
        created_at,
        updated_at: created_at,
        leader_id: AgentId::from("lead"),
        leader_session: Some(SessionId::from("session-leader")),
        allowed_paths: vec!["crates/core/contracts".into()],
        hidden_terminal_pages: Vec::new(),
        teammate_default_model: Some(MemberModel::Specific {
            provider: "openai".into(),
            model: "gpt-5".into(),
            reasoning_effort: Some("high".into()),
        }),
        teammate_backend: TeamBackend::InProcess,
        revision: 1,
        members: vec![member],
    };

    let json = serde_json::to_value(&manifest).unwrap();
    assert_eq!(json["members"][0]["name"], "explorer");
    assert_eq!(json["members"][0]["backend"], "in_process");
    assert_eq!(json["members"][0]["status"], "running");
    assert_eq!(json["members"][0]["task_id"], "task-1");

    let restored: TeamManifest = serde_json::from_value(json).unwrap();
    assert_eq!(restored, manifest);
}

/// 旧档案没有新增字段：按未配置与进程内兼容读取，不能拒绝整份档案。
#[test]
fn a_legacy_manifest_without_snapshot_fields_still_loads() {
    let created_at = Utc.with_ymd_and_hms(2026, 12, 7, 9, 0, 0).unwrap();
    let value = serde_json::json!({
        "team_id": "team-1",
        "name": "refactor",
        "description": null,
        "created_at": created_at,
        "updated_at": created_at,
        "leader_id": "lead",
        "leader_session": "session-leader",
        "allowed_paths": ["/legacy/team/path"],
        "hidden_terminal_pages": [],
        "revision": 1,
        "members": [{
            "member_id": "member-1",
            "name": "explorer",
            "member_agent_id": "agent-1",
            "agent_type": null,
            "backend": "in_process",
            "cwd": "workspace",
            "initial_task": null,
            "model": null,
            "color": null,
            "force_plan": false,
            "status": "idle",
            "permission_mode": null,
            "joined_at": created_at,
            "updated_at": created_at,
            "task_id": null
        }]
    });

    let manifest: TeamManifest = serde_json::from_value(value).unwrap();
    assert_eq!(manifest.teammate_default_model, None);
    assert_eq!(manifest.teammate_backend, TeamBackend::InProcess);
    assert_eq!(manifest.members[0].pre_plan_mode, None);
    assert_eq!(manifest.allowed_paths.len(), 1);
    assert_eq!(manifest.allowed_paths[0].path, "/legacy/team/path");
    assert_eq!(manifest.allowed_paths[0].added_by, "unknown");
    assert_eq!(manifest.allowed_paths[0].added_at, None);
    assert_eq!(
        manifest.allowed_paths[0].capabilities,
        vec![
            PathCapability::Read,
            PathCapability::Edit,
            PathCapability::Write
        ]
    );
}

#[test]
fn team_and_member_enums_serialize_as_snake_case() {
    assert_eq!(serde_json::to_value(TeamRole::Leader).unwrap(), "leader");
    assert_eq!(serde_json::to_value(TeamBackend::Iterm2).unwrap(), "iterm2");
    assert_eq!(
        serde_json::to_value(MemberStatus::ShutdownRequested).unwrap(),
        "shutdown_requested"
    );
    assert_eq!(
        serde_json::to_value(MemberPhase::ToolRunning).unwrap(),
        "tool_running"
    );
    assert_eq!(
        serde_json::to_value(IdleReason::Blocked).unwrap(),
        "blocked"
    );
    assert_eq!(
        serde_json::to_value(CompletionStatus::Stopped).unwrap(),
        "stopped"
    );
}
