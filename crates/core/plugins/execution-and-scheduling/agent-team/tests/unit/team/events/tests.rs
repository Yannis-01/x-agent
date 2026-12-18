//! 团队事件出口：属性体装配、领域信封的填充，以及"不发射形状"。
//!
//! 这些用例不启动 Cordis：发射路径（`ctx.emit` → 公开投影）由集成用例覆盖，这里只钉住"发给总线
//! 的信封长什么样"——来源没填、会话没进外层、属性漏字段或把可缺省字段写成 `null`，都会在这里失败。

use agent_team_contracts::team::MemberStatus;
use core_domain_events::EventVisibility;

use super::*;

#[test]
fn status_properties_carry_the_single_status_field() {
    let running = member_status_changed_properties(
        "refactor",
        "explorer",
        Some("agent-1"),
        Some("parent-session"),
        MemberStatus::Running,
    );
    assert_eq!(running.team_name, "refactor");
    assert_eq!(running.member_name, "explorer");
    assert_eq!(running.member_agent_id.as_deref(), Some("agent-1"));
    assert_eq!(running.session_id.as_deref(), Some("parent-session"));
    assert_eq!(
        running.member_status,
        EventTeamMemberStatusChangedPropertiesMemberStatus::Running
    );

    let shut = member_status_changed_properties(
        "refactor",
        "explorer",
        None,
        None,
        MemberStatus::ShutdownRequested,
    );
    assert_eq!(
        shut.member_status,
        EventTeamMemberStatusChangedPropertiesMemberStatus::ShutdownRequested
    );
    assert!(shut.member_agent_id.is_none());
    assert!(shut.session_id.is_none());
}

#[test]
fn mode_properties_keep_previous_mode_optional() {
    let changed = member_mode_changed_properties(
        "refactor",
        "explorer",
        Some("agent-1"),
        Some("parent-session"),
        None,
        "acceptEdits",
        "lead",
    );
    assert_eq!(changed.current_mode, "acceptEdits");
    assert!(changed.previous_mode.is_none());
    assert_eq!(changed.changed_by, "lead");
}

#[test]
fn terminated_properties_use_the_reason_vocabulary() {
    let terminated = member_terminated_properties(
        "refactor",
        "explorer",
        Some("parent-session"),
        TERMINATED_REASON,
    );
    assert_eq!(terminated.reason, "terminated");

    let disbanded = member_terminated_properties("refactor", "explorer", None, DISBANDED_REASON);
    assert_eq!(disbanded.reason, "disbanded");
    assert!(disbanded.session_id.is_none());
}

#[test]
fn deleted_and_inbox_properties_have_no_session_binding() {
    let deleted = team_deleted_properties(Some("refactor"));
    assert_eq!(deleted.team_name.as_deref(), Some("refactor"));
    assert!(
        deleted.session_id.is_none(),
        "team.deleted is published on the global stream with the session left absent"
    );

    let message = inbox_message_properties(
        "refactor",
        "explorer",
        "lead",
        "look at the parser",
        "2026-12-15T09:00:00Z",
    );
    assert_eq!(message.recipient_name, "explorer");
    assert_eq!(message.sender_name, "lead");
    assert_eq!(message.message_text, "look at the parser");
    assert_eq!(message.timestamp, "2026-12-15T09:00:00Z");
}

#[test]
fn envelope_fills_the_outer_fields() {
    let properties = member_status_changed_properties(
        "refactor",
        "explorer",
        Some("agent-1"),
        Some("parent-session"),
        MemberStatus::Running,
    );
    let envelope = envelope(
        TeamMemberStatusChangedEvent::NAME,
        Some("parent-session"),
        properties,
    );
    assert_eq!(envelope.r#type, "team.member.status.changed");
    assert_eq!(envelope.source.as_deref(), Some("agent-team"));
    assert_eq!(envelope.session_id.as_deref(), Some("parent-session"));
    // 5 类 team 事件都是对外事件：信封可见性固定为公开，注册器映射只放行公开信封。
    assert_eq!(envelope.visibility, EventVisibility::Public);
    // 33 字符的标识形如 UUID：8-4-4-4-12 的十六进制与连字符。
    assert_eq!(envelope.uuid.len(), 36, "{}", envelope.uuid);
    assert_eq!(envelope.uuid.as_bytes()[8], b'-');
    assert_eq!(envelope.uuid.as_bytes()[13], b'-');
    // 时间形如 `2026-12-15T09:00:00.123Z`：固定长度、以 Z 收尾、按毫秒精度。
    assert_eq!(envelope.timestamp.len(), 24, "{}", envelope.timestamp);
    assert!(envelope.timestamp.ends_with('Z'));
    assert_eq!(envelope.r#type, TeamMemberStatusChangedEvent::NAME);
}

#[test]
fn envelope_without_a_session_leaves_it_absent() {
    let envelope = envelope(
        TeamDeletedEvent::NAME,
        None,
        team_deleted_properties(Some("refactor")),
    );
    assert!(
        envelope.session_id.is_none(),
        "a global event carries no session"
    );
    assert_eq!(envelope.r#type, "team.deleted");
}

#[test]
fn event_ids_advance_and_stay_unique() {
    let first = now_event_id();
    let second = now_event_id();
    assert_ne!(first, second, "两个信封不能共用同一个标识");
    assert_eq!(first.len(), 36);
}

#[test]
fn disabled_sink_is_a_no_op_for_every_event() {
    // 不经过 Cordis 的装配用 `disabled`：所有方法都必须在没有上下文时安静返回，不能 panic。
    let sink = TeamEventSink::disabled();
    sink.member_status_changed(
        "refactor",
        "explorer",
        Some("agent-1"),
        None,
        MemberStatus::Idle,
    );
    sink.member_mode_changed("refactor", "explorer", None, None, None, "plan", "lead");
    sink.member_terminated("refactor", "explorer", None, TERMINATED_REASON);
    sink.team_deleted(Some("refactor"));
    sink.inbox_message("refactor", "explorer", "lead", "hi", "2026-12-15T09:00:00Z");
}
