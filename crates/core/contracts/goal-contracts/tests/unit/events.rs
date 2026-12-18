//! `session.goal.updated` 统一信封工厂的单元测试；由 `src/lib.rs` 经 `#[path]` 挂入。

use super::*;

#[test]
fn the_envelope_carries_the_public_visibility_and_the_session() {
    let properties = EventSessionGoalUpdatedProperties {
        session_id: "s".into(),
        goal: None,
    };
    let envelope = SessionGoalUpdatedEvent::envelope(
        "0192f0a1-7c3b-7cc8-9d2e-5a4f1b0c8e21".into(),
        "2026-12-17T00:00:00.000Z".into(),
        "s",
        properties,
    );
    assert_eq!(envelope.uuid, "0192f0a1-7c3b-7cc8-9d2e-5a4f1b0c8e21");
    assert_eq!(envelope.r#type, "session.goal.updated");
    assert_eq!(envelope.visibility, EventVisibility::Public);
    assert_eq!(envelope.timestamp, "2026-12-17T00:00:00.000Z");
    assert_eq!(envelope.source.as_deref(), Some(EVENT_SOURCE));
    assert_eq!(envelope.session_id.as_deref(), Some("s"));
    assert_eq!(envelope.properties.session_id, "s");
    assert!(envelope.properties.goal.is_none());
}

/// 载荷序列化成带 `sessionID` 的对象：读侧直通翻译按对象处理，字段名与 wire 契约一致。
#[test]
fn the_properties_serialize_with_the_wire_field_names() {
    let envelope = SessionGoalUpdatedEvent::envelope(
        "0192f0a1-7c3b-7cc8-9d2e-5a4f1b0c8e21".into(),
        "2026-12-17T00:00:00.000Z".into(),
        "s",
        EventSessionGoalUpdatedProperties {
            session_id: "s".into(),
            goal: None,
        },
    );
    let properties = serde_json::to_value(&envelope.properties).expect("the payload serializes");
    assert_eq!(properties["sessionID"], "s");
    // 目标被清除时 `goal` 是 JSON 的 null，不是缺失的字段。
    assert!(properties.get("goal").is_some());
    assert!(properties["goal"].is_null());
}
