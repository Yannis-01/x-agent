//! `team.*` 读侧翻译的单元测试；由 `src/plugin/sdk_event_adapter/conversions/team.rs` 挂入。

use super::*;
use core_contracts::sse_event::EnvelopeVisibility;
use serde_json::json;

/// 信封路径的记录：发射出口固定写入来源，载荷是 wire 属性体。
///
/// 会话级三类带 leader 会话（外层与 `properties.sessionID` 同值）；进程级两类不带。
fn envelope_record(
    event_type: &str,
    properties: serde_json::Value,
    session: Option<&str>,
) -> PublicEventEnvelope {
    let mut event = PublicEventEnvelope::new(
        "0192f0a1-7c3b-7cc8-9d2e-5a4f1b0c8e51",
        event_type,
        "2026-12-17T00:00:00.000Z",
        properties,
    )
    .with_visibility(EnvelopeVisibility::Public)
    .with_source(SOURCE);
    if let Some(session) = session {
        event.session_id = Some(session.into());
    }
    event
}

/// 旧闭包路径写入的记录：账本读侧合成信封，不带来源，载荷已是 wire 属性体。
fn legacy_record(
    event_type: &str,
    properties: serde_json::Value,
    session: Option<&str>,
) -> PublicEventEnvelope {
    let mut event = PublicEventEnvelope::new(
        "0192f0a1-7c3b-7cc8-9d2e-5a4f1b0c8e52",
        event_type,
        "2026-12-17T00:00:00.000Z",
        properties,
    )
    .with_visibility(EnvelopeVisibility::Public);
    if let Some(session) = session {
        event.session_id = Some(session.into());
    }
    event
}

/// 会话级三类的完整载荷（发射侧的落账形状：`sessionID` 与外层同值）。
fn status_properties() -> serde_json::Value {
    json!({
        "sessionID": "parent-session",
        "team_name": "refactor",
        "member_name": "explorer",
        "member_status": "running",
        "member_agent_id": "agent-1",
    })
}

#[test]
fn envelope_path_status_changed_translates_to_the_legacy_payload_shape() {
    let event = envelope_record(
        "team.member.status.changed",
        status_properties(),
        Some("parent-session"),
    );
    let (sdk_type, properties) = status_changed(&event)
        .unwrap()
        .expect("envelope-path properties are converted")
        .into_parts();
    assert_eq!(sdk_type, "team.member.status.changed");
    // 属性体直通：与旧闭包投影（`to_value(properties)`）逐字段一致。
    assert_eq!(properties, status_properties());
    // 剥完仍能被 SDK 契约类型严格解析（`deny_unknown_fields`）。
    let parsed: core_wire::events::team::EventTeamMemberStatusChangedProperties =
        serde_json::from_value(properties).unwrap();
    assert_eq!(
        parsed.member_status,
        core_wire::events::team::EventTeamMemberStatusChangedPropertiesMemberStatus::Running
    );
}

#[test]
fn envelope_path_mode_changed_translates_to_the_legacy_payload_shape() {
    let properties = json!({
        "sessionID": "parent-session",
        "team_name": "refactor",
        "member_name": "explorer",
        "member_agent_id": "agent-1",
        "previous_mode": "default",
        "current_mode": "acceptEdits",
        "changed_by": "lead",
    });
    let event = envelope_record(
        "team.member.mode.changed",
        properties.clone(),
        Some("parent-session"),
    );
    let (sdk_type, converted) = mode_changed(&event)
        .unwrap()
        .expect("envelope-path properties are converted")
        .into_parts();
    assert_eq!(sdk_type, "team.member.mode.changed");
    assert_eq!(converted, properties);
}

#[test]
fn envelope_path_terminated_translates_to_the_legacy_payload_shape() {
    let properties = json!({
        "sessionID": "parent-session",
        "team_name": "refactor",
        "member_name": "explorer",
        "reason": "terminated",
    });
    let event = envelope_record(
        "team.member.terminated",
        properties.clone(),
        Some("parent-session"),
    );
    let (sdk_type, converted) = member_terminated(&event)
        .unwrap()
        .expect("envelope-path properties are converted")
        .into_parts();
    assert_eq!(sdk_type, "team.member.terminated");
    assert_eq!(converted, properties);
}

#[test]
fn envelope_path_inbox_message_translates_to_the_legacy_payload_shape() {
    let properties = json!({
        "team_name": "refactor",
        "recipient_name": "explorer",
        "sender_name": "lead",
        "message_text": "look at the parser",
        "timestamp": "2026-12-15T09:00:00Z",
    });
    let mut event = envelope_record("team.inbox.message", properties.clone(), None);
    let (sdk_type, converted) = inbox_message(&event)
        .unwrap()
        .expect("envelope-path properties are converted")
        .into_parts();
    assert_eq!(sdk_type, "team.inbox.message");
    assert_eq!(converted, properties);
    // 进程级事实不带会话：`sessionID` 保持缺键，不注入。
    assert!(converted.get("sessionID").is_none(), "{converted}");

    event.session_id = Some("routed".into());
    let (_, routed) = inbox_message(&event).unwrap().unwrap().into_parts();
    assert_eq!(routed, properties);
    serde_json::from_value::<EventTeamInboxMessageProperties>(routed).unwrap();
}

#[test]
fn envelope_path_deleted_translates_to_the_legacy_payload_shape() {
    let properties = json!({"team_name": "refactor"});
    let event = envelope_record("team.deleted", properties.clone(), None);
    let (sdk_type, converted) = deleted(&event)
        .unwrap()
        .expect("envelope-path properties are converted")
        .into_parts();
    assert_eq!(sdk_type, "team.deleted");
    assert_eq!(converted, properties);
    // 可缺省的会话保持缺键（与旧投影「an absent session must stay a missing key」一致）。
    assert!(converted.get("sessionID").is_none(), "{converted}");
}

/// 可缺省字段缺省时键不出现；信封外层缺会话时不注入 `sessionID`。
#[test]
fn envelope_path_records_without_a_session_inject_nothing() {
    let properties = json!({
        "team_name": "refactor",
        "member_name": "explorer",
        "member_status": "idle",
    });
    let event = envelope_record("team.member.status.changed", properties.clone(), None);
    let (_, converted) = status_changed(&event)
        .unwrap()
        .expect("envelope-path properties are converted")
        .into_parts();
    assert!(converted.get("sessionID").is_none(), "{converted}");
    assert_eq!(converted, properties);
}

/// 旧闭包路径写入的记录不带来源，载荷已是 wire 属性体：交回直通口径。
#[test]
fn legacy_records_without_the_source_pass_through() {
    let session_events = [
        "team.member.status.changed",
        "team.member.mode.changed",
        "team.member.terminated",
    ];
    for event_type in session_events {
        let event = legacy_record(event_type, status_properties(), Some("parent-session"));
        assert!(
            status_changed(&event).unwrap().is_none(),
            "already-shaped payloads are handed back for passthrough"
        );
    }
    let inbox = legacy_record("team.inbox.message", status_properties(), None);
    assert!(inbox_message(&inbox).unwrap().is_none());
    let deletion = legacy_record("team.deleted", json!({"team_name": "refactor"}), None);
    assert!(deleted(&deletion).unwrap().is_none());
}

/// 载荷不是对象的新记录判为非法。
#[test]
fn invalid_new_format_records_fail() {
    let event = envelope_record(
        "team.member.status.changed",
        json!("not an object"),
        Some("parent-session"),
    );
    assert!(status_changed(&event).is_err());
    let positional = envelope_record("team.deleted", json!([null, "team"]), None);
    assert!(deleted(&positional).is_err());
    let event = envelope_record("team.deleted", json!(42), None);
    assert!(deleted(&event).is_err());
}

/// 完整 wire 帧（实例流）：信封路径新记录与旧闭包记录的对外形状逐字节一致，
/// 只有事实号允许不同。
#[test]
fn wire_frames_match_the_envelope_and_legacy_paths() {
    use crate::plugin::sdk_event_adapter::conversions::data;

    let new_event = envelope_record(
        "team.member.status.changed",
        status_properties(),
        Some("parent-session"),
    );
    let frame = data::convert(&new_event, "journal:1", None, false, Some(status_changed)).unwrap();
    assert_eq!(frame.event, "team.member.status.changed");
    assert_eq!(
        frame.data,
        json!({
            "id": "journal:1",
            "type": "team.member.status.changed",
            "properties": {
                "sessionID": "parent-session",
                "team_name": "refactor",
                "member_name": "explorer",
                "member_status": "running",
                "member_agent_id": "agent-1",
            },
        })
    );

    // 旧记录：载荷同形状（旧闭包 `to_value(properties)` 的产物），合成信封带会话，
    // 直通口径注入同一个 `sessionID`，wire 帧逐字段一致。
    let legacy = legacy_record(
        "team.member.status.changed",
        status_properties(),
        Some("parent-session"),
    );
    let legacy_frame =
        data::convert(&legacy, "journal:2", None, false, Some(status_changed)).unwrap();
    assert_eq!(legacy_frame.event, frame.event);
    assert_eq!(legacy_frame.data["type"], frame.data["type"]);
    assert_eq!(legacy_frame.data["properties"], frame.data["properties"]);
}

/// 全局流帧（进程级事实）：`directory` 外壳与载荷形状在新旧两代记录上一致
/// （进程级记录不带目录，`directory` 为 `null`）。
#[test]
fn global_frames_match_the_envelope_and_legacy_paths() {
    use crate::plugin::sdk_event_adapter::conversions::data;

    let properties = json!({
        "team_name": "refactor",
        "recipient_name": "explorer",
        "sender_name": "lead",
        "message_text": "look at the parser",
        "timestamp": "2026-12-15T09:00:00Z",
    });
    let new_event = envelope_record("team.inbox.message", properties.clone(), None);
    let frame = data::convert(&new_event, "journal:3", None, true, Some(inbox_message)).unwrap();
    assert_eq!(frame.event, "team.inbox.message");
    assert_eq!(
        frame.data,
        json!({
            "directory": null,
            "payload": {
                "id": "journal:3",
                "type": "team.inbox.message",
                "properties": properties,
            },
        })
    );

    let legacy = legacy_record("team.inbox.message", properties.clone(), None);
    let legacy_frame =
        data::convert(&legacy, "journal:4", None, true, Some(inbox_message)).unwrap();
    assert_eq!(legacy_frame.event, frame.event);
    assert_eq!(
        legacy_frame.data["payload"]["type"],
        frame.data["payload"]["type"]
    );
    assert_eq!(
        legacy_frame.data["payload"]["properties"],
        frame.data["payload"]["properties"]
    );
}
