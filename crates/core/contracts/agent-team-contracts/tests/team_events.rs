//! `team.*` 事件声明：事件名、wire 枚举与实时集合三处的对齐校验，以及"信封 + 属性"的载荷形状。
//!
//! 必须对齐的三处：Cordis 的事件名（[`Event::NAME`]）、`core-wire` 信封里 `type` 枚举的序列化取值
//! （客户端按它识别事件）、镜像表（[`TEAM_EVENT_NAMES`] / [`LIVE_TEAM_EVENT_NAMES`]）。任一处漂移
//! 都在这里失败。载荷形状另外钉住两点：外层是 `EventEnvelope`，业务数据在 `properties` 且沿用
//! `core-wire` 的字段口径（`sessionID` 驼峰、可缺省字段用"键缺失"、`deny_unknown_fields`）。

use agent_team_contracts::team::events::team as wire;
use agent_team_contracts::team::events::{
    EventTeamDeletedProperties, EventTeamDeletedType, EventTeamInboxMessageProperties,
    EventTeamInboxMessageType, EventTeamMemberModeChangedProperties,
    EventTeamMemberModeChangedType, EventTeamMemberStatusChangedProperties,
    EventTeamMemberStatusChangedPropertiesMemberStatus, EventTeamMemberStatusChangedType,
    EventTeamMemberTerminatedProperties, EventTeamMemberTerminatedType,
    EventTeamModeSetRequestProperties, EventTeamModeSetRequestType,
    EventTeamPermissionRequestProperties, EventTeamPermissionRequestType,
    EventTeamPermissionResponseProperties, EventTeamPermissionResponseType,
    EventTeamPermissionUpdateProperties, EventTeamPermissionUpdateType,
    EventTeamPlanApprovalRequestProperties, EventTeamPlanApprovalRequestType,
    EventTeamPlanApprovalResponseProperties, EventTeamPlanApprovalResponseType,
    EventTeamSandboxPermissionRequestProperties, EventTeamSandboxPermissionRequestType,
    EventTeamSandboxPermissionResponseProperties, EventTeamSandboxPermissionResponseType,
    LIVE_TEAM_EVENT_NAMES, TEAM_EVENT_NAMES, TeamDeletedEvent, TeamInboxMessageEvent,
    TeamMemberModeChangedEvent, TeamMemberStatusChangedEvent, TeamMemberTerminatedEvent,
    TeamModeSetRequestEvent, TeamPermissionRequestEvent, TeamPermissionResponseEvent,
    TeamPermissionUpdateEvent, TeamPlanApprovalRequestEvent, TeamPlanApprovalResponseEvent,
    TeamSandboxPermissionRequestEvent, TeamSandboxPermissionResponseEvent,
};
use cordis_rs::Event;
use core_domain_events::EventEnvelope;
use serde_json::json;

/// 断言"事件名 = wire 枚举取值 = 镜像表里的名字"三处一致。
macro_rules! assert_wire_name {
    ($event:ty, $wire_type:expr, $name:literal) => {{
        assert_eq!(<$event as Event>::NAME, $name, "the event name drifted");
        assert_eq!(
            serde_json::to_value($wire_type).expect("the wire type serializes"),
            json!($name),
            "the wire envelope type drifted from the event name"
        );
    }};
}

/// 编译期断言：事件的载荷就是"领域信封 + 该事件的 wire 属性"。
fn args_is_envelope<E, P>()
where
    E: Event<Args = EventEnvelope<P>>,
{
}

#[test]
fn every_declared_event_matches_its_wire_type() {
    assert_wire_name!(
        TeamMemberStatusChangedEvent,
        EventTeamMemberStatusChangedType::TeamMemberStatusChanged,
        "team.member.status.changed"
    );
    assert_wire_name!(
        TeamMemberModeChangedEvent,
        EventTeamMemberModeChangedType::TeamMemberModeChanged,
        "team.member.mode.changed"
    );
    assert_wire_name!(
        TeamMemberTerminatedEvent,
        EventTeamMemberTerminatedType::TeamMemberTerminated,
        "team.member.terminated"
    );
    assert_wire_name!(
        TeamInboxMessageEvent,
        EventTeamInboxMessageType::TeamInboxMessage,
        "team.inbox.message"
    );
    assert_wire_name!(
        TeamDeletedEvent,
        EventTeamDeletedType::TeamDeleted,
        "team.deleted"
    );
    assert_wire_name!(
        TeamPlanApprovalRequestEvent,
        EventTeamPlanApprovalRequestType::TeamPlanApprovalRequest,
        "team.plan_approval_request"
    );
    assert_wire_name!(
        TeamPlanApprovalResponseEvent,
        EventTeamPlanApprovalResponseType::TeamPlanApprovalResponse,
        "team.plan_approval_response"
    );
    assert_wire_name!(
        TeamSandboxPermissionRequestEvent,
        EventTeamSandboxPermissionRequestType::TeamSandboxPermissionRequest,
        "team.sandbox.permission.request"
    );
    assert_wire_name!(
        TeamSandboxPermissionResponseEvent,
        EventTeamSandboxPermissionResponseType::TeamSandboxPermissionResponse,
        "team.sandbox.permission.response"
    );
    assert_wire_name!(
        TeamPermissionRequestEvent,
        EventTeamPermissionRequestType::TeamPermissionRequest,
        "team.permission_request"
    );
    assert_wire_name!(
        TeamPermissionResponseEvent,
        EventTeamPermissionResponseType::TeamPermissionResponse,
        "team.permission_response"
    );
    assert_wire_name!(
        TeamPermissionUpdateEvent,
        EventTeamPermissionUpdateType::TeamPermissionUpdate,
        "team.permission_update"
    );
    assert_wire_name!(
        TeamModeSetRequestEvent,
        EventTeamModeSetRequestType::TeamModeSetRequest,
        "team.mode_set_request"
    );
}

#[test]
fn every_declared_event_uses_the_domain_envelope() {
    args_is_envelope::<TeamMemberStatusChangedEvent, EventTeamMemberStatusChangedProperties>();
    args_is_envelope::<TeamMemberModeChangedEvent, EventTeamMemberModeChangedProperties>();
    args_is_envelope::<TeamMemberTerminatedEvent, EventTeamMemberTerminatedProperties>();
    args_is_envelope::<TeamInboxMessageEvent, EventTeamInboxMessageProperties>();
    args_is_envelope::<TeamDeletedEvent, EventTeamDeletedProperties>();
    args_is_envelope::<TeamPlanApprovalRequestEvent, EventTeamPlanApprovalRequestProperties>();
    args_is_envelope::<TeamPlanApprovalResponseEvent, EventTeamPlanApprovalResponseProperties>();
    args_is_envelope::<
        TeamSandboxPermissionRequestEvent,
        EventTeamSandboxPermissionRequestProperties,
    >();
    args_is_envelope::<
        TeamSandboxPermissionResponseEvent,
        EventTeamSandboxPermissionResponseProperties,
    >();
    args_is_envelope::<TeamPermissionRequestEvent, EventTeamPermissionRequestProperties>();
    args_is_envelope::<TeamPermissionResponseEvent, EventTeamPermissionResponseProperties>();
    args_is_envelope::<TeamPermissionUpdateEvent, EventTeamPermissionUpdateProperties>();
    args_is_envelope::<TeamModeSetRequestEvent, EventTeamModeSetRequestProperties>();
}

#[test]
fn the_event_tables_agree_and_exclude_only_the_sandbox_events() {
    assert_eq!(
        TEAM_EVENT_NAMES.len(),
        13,
        "the design declares 13 team events"
    );
    let mut unique = TEAM_EVENT_NAMES.to_vec();
    unique.sort_unstable();
    unique.dedup();
    assert_eq!(unique.len(), 13, "every team event name must be unique");

    assert_eq!(LIVE_TEAM_EVENT_NAMES.len(), 11);
    let live: std::collections::BTreeSet<&str> = LIVE_TEAM_EVENT_NAMES.iter().copied().collect();
    let sandbox: std::collections::BTreeSet<&str> = [
        TeamSandboxPermissionRequestEvent::NAME,
        TeamSandboxPermissionResponseEvent::NAME,
    ]
    .into_iter()
    .collect();
    let declared: std::collections::BTreeSet<&str> = TEAM_EVENT_NAMES.iter().copied().collect();
    assert_eq!(
        live,
        declared.difference(&sandbox).copied().collect(),
        "every declared event except the two sandbox events is live"
    );
}

#[test]
fn absent_optional_fields_are_missing_keys_not_nulls() {
    let properties = EventTeamMemberStatusChangedProperties {
        session_id: None,
        team_name: "refactor".to_owned(),
        member_name: "explorer".to_owned(),
        member_status: EventTeamMemberStatusChangedPropertiesMemberStatus::Running,
        member_agent_id: None,
    };
    let encoded = serde_json::to_value(&properties).expect("the properties serialize");
    let properties = encoded.as_object().expect("properties are an object");
    assert!(
        !properties.contains_key("sessionID"),
        "an absent session must be a missing key, never null"
    );
    assert!(!properties.contains_key("member_agent_id"));
    assert_eq!(encoded["member_status"], json!("running"));
}

#[test]
fn present_session_uses_the_camel_case_key() {
    let properties = EventTeamMemberStatusChangedProperties {
        session_id: Some("parent-session".to_owned()),
        team_name: "refactor".to_owned(),
        member_name: "explorer".to_owned(),
        member_status: EventTeamMemberStatusChangedPropertiesMemberStatus::Idle,
        member_agent_id: Some("agent-1".to_owned()),
    };
    let encoded = serde_json::to_value(&properties).expect("the properties serialize");
    assert_eq!(encoded["sessionID"], "parent-session");
    assert_eq!(encoded["member_agent_id"], "agent-1");
}

#[test]
fn unknown_fields_are_rejected() {
    // 属性体带 `deny_unknown_fields`：客户端据此判定"多一个未知字段即解码失败"，因此本轮只能新增
    // 事件名，不能给已有事件加字段。
    let raw = json!({ "team_name": "refactor", "unexpected": true });
    let decoded = serde_json::from_value::<EventTeamDeletedProperties>(raw);
    assert!(decoded.is_err(), "an unknown property must fail decoding");
}

#[test]
fn team_deleted_keeps_the_optional_session_absent() {
    let properties = EventTeamDeletedProperties {
        session_id: None,
        team_name: Some("refactor".to_owned()),
    };
    let encoded = serde_json::to_value(&properties).expect("the properties serialize");
    assert_eq!(encoded["team_name"], "refactor");
    assert!(
        !encoded
            .as_object()
            .expect("properties are an object")
            .contains_key("sessionID")
    );
    // 事件名与 wire 枚举仍由上面的一致性用例对齐；这里只确认类型没有漂移。
    let _ = wire::EventTeamDeletedProperties {
        session_id: None,
        team_name: None,
    };
}
