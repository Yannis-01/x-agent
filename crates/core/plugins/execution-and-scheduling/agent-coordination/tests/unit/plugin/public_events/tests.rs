//! 团队事件的公开投影：载荷取信封里的 `properties` 体、作用域按类型固定、缺会话标识即丢弃。
//!
//! 这些用例直接调投影函数，不启动 Cordis：装配与投递路径由 `tests/plugin.rs` 的端到端用例覆盖，
//! 这里钉住"投影出来的通知长什么样"——把领域信封整只塞进载荷、把无会话的事件降级成进程事件、
//! 或者漏掉"信封缺失时回退到 properties.sessionID"的口径，都会在这里失败。

use core_domain_events::EventEnvelope;
use core_runtime_services::public_events::NotificationScope;

use agent_coordination_contracts::team::events::{
    EventTeamDeletedProperties, EventTeamInboxMessageProperties,
    EventTeamMemberStatusChangedProperties, EventTeamMemberStatusChangedPropertiesMemberStatus,
};

use super::*;

/// 构造一个测试用信封：外层字段取固定值，只让会话随用例变化。
fn envelope<P>(event_type: &str, session_id: Option<&str>, properties: P) -> EventEnvelope<P> {
    let envelope = EventEnvelope::new(
        "0192f0c0-0000-7000-8000-000000000000",
        event_type,
        "2026-12-15T09:00:00.000Z",
        properties,
    )
    .with_source("agent-coordination");
    match session_id {
        Some(session) => envelope.with_session_id(session),
        None => envelope,
    }
}

/// 会话级断言：通知按给定会话路由。
fn assert_session_scope(scope: &NotificationScope, expected: &str) {
    match scope {
        NotificationScope::Session { session_id } => assert_eq!(session_id, expected),
        _ => panic!("the notification must be routed to the leader session"),
    }
}

/// 进程级断言：通知进入全局流。
fn assert_process_scope(scope: &NotificationScope) {
    assert!(
        matches!(scope, NotificationScope::Process),
        "the notification must be routed to the process stream"
    );
}

/// 状态事件的属性体：会话写进 `properties.sessionID`。
fn status_properties(session_id: Option<&str>) -> EventTeamMemberStatusChangedProperties {
    EventTeamMemberStatusChangedProperties {
        session_id: session_id.map(str::to_owned),
        team_name: "refactor".to_owned(),
        member_name: "explorer".to_owned(),
        member_status: EventTeamMemberStatusChangedPropertiesMemberStatus::Running,
        member_agent_id: Some("agent-1".to_owned()),
    }
}

#[test]
fn status_change_is_routed_to_the_leader_session() {
    let payload = envelope(
        "team.member.status.changed",
        Some("parent-session"),
        status_properties(Some("parent-session")),
    );
    let notification = status_changed(&payload).expect("a session-bound event is published");
    assert_eq!(notification.event_type, "team.member.status.changed");
    assert_session_scope(&notification.scope, "parent-session");
    assert!(notification.parent_session_id.is_none());
    // 载荷是 properties 体：不含领域信封的字段，否则客户端严格解码会多出未知字段。
    let properties = notification
        .payload
        .as_object()
        .expect("the payload is an object");
    assert!(!properties.contains_key("uuid"));
    assert!(!properties.contains_key("type"));
    assert!(!properties.contains_key("properties"));
    assert!(!properties.contains_key("timestamp"));
    assert_eq!(properties["team_name"], "refactor");
    assert_eq!(properties["member_name"], "explorer");
    assert_eq!(properties["member_status"], "running");
    assert_eq!(properties["sessionID"], "parent-session");
}

#[test]
fn routing_falls_back_to_the_properties_session() {
    // 外层没填会话时用 properties.sessionID：旧生产者或漏填外层的事件仍然能被正确路由。
    let payload = envelope(
        "team.member.status.changed",
        None,
        status_properties(Some("parent-session")),
    );
    let notification = status_changed(&payload).expect("the properties session routes the event");
    assert_session_scope(&notification.scope, "parent-session");
}

#[test]
fn a_status_change_without_any_session_is_dropped() {
    let payload = envelope("team.member.status.changed", None, status_properties(None));
    assert!(
        status_changed(&payload).is_none(),
        "a session event without a session must be dropped, never downgraded to the process stream"
    );
}

#[test]
fn inbox_messages_and_deletions_go_to_the_process_stream() {
    let message = envelope(
        "team.inbox.message",
        None,
        EventTeamInboxMessageProperties {
            team_name: "refactor".to_owned(),
            recipient_name: "explorer".to_owned(),
            sender_name: "lead".to_owned(),
            message_text: "look at the parser".to_owned(),
            timestamp: "2026-12-15T09:00:00Z".to_owned(),
        },
    );
    let notification = inbox_message(&message).expect("the message is published");
    assert_eq!(notification.event_type, "team.inbox.message");
    assert_process_scope(&notification.scope);
    assert_eq!(notification.payload["message_text"], "look at the parser");

    let deletion = envelope(
        "team.deleted",
        None,
        EventTeamDeletedProperties {
            session_id: None,
            team_name: Some("refactor".to_owned()),
        },
    );
    let notification = deleted(&deletion).expect("the deletion is published");
    assert_eq!(notification.event_type, "team.deleted");
    assert_process_scope(&notification.scope);
    assert_eq!(notification.payload["team_name"], "refactor");
    assert!(
        !notification
            .payload
            .as_object()
            .expect("the payload is an object")
            .contains_key("sessionID"),
        "an absent session must stay a missing key"
    );
}
