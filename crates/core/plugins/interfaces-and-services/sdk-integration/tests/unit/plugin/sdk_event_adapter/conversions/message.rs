//! 消息事件转换：会话侧的移除载荷改写成 SDK 的消息结构，结果能按 SDK 类型解码。
use super::*;
use serde_json::json;
use core_contracts::sse_event::EnvelopeVisibility;
use core_wire::events::message::EventMessageRemovedProperties;

use crate::plugin::sdk_event_adapter::conversions::data;

fn event(kind: &str, properties: Value) -> PublicEventEnvelope {
    PublicEventEnvelope::new(
        "0192f0a1-7c3b-7cc8-9d2e-5a4f1b0c8e21",
        kind,
        "2026-12-08T02:08:00.407Z",
        properties,
    )
    .with_visibility(EnvelopeVisibility::Public)
    .with_session_id("s")
}

fn adapted(properties: Value) -> Value {
    let converted = removed(&event("message.removed", properties))
        .unwrap()
        .expect("the removal notification is always converted");
    let (kind_out, properties) = converted.into_parts();
    assert_eq!(kind_out, "message.removed");
    properties
}

/// 一条会话侧投影出来的消息结构：字段与会话插件发布的一致（含 `parentID`）。
fn info(role: &str, parent_id: Value) -> Value {
    let mut info = json!({
        "id": "m-1",
        "sessionID": "s",
        "role": role,
        "time": { "created": 1.0 },
        "modelID": "",
        "providerID": "",
        "agent": "",
    });
    info["parentID"] = parent_id;
    info
}

/// SDV for the removal notification.
/// # Brief
/// The converted properties decode as the public `message.removed` event for every role the session
/// projects: the user structure never carries `parentID`, the assistant structure only carries it
/// when it names a parent.
#[test]
fn sdv_removed_properties_decode_as_the_sdk_event() {
    for (label, properties) in [
        (
            "user with a null parent",
            json!({"sessionID": "s", "messageID": "m-1", "info": info("user", Value::Null)}),
        ),
        (
            "user with a parent",
            json!({"sessionID": "s", "messageID": "m-1", "info": info("user", json!("m-0"))}),
        ),
        (
            "assistant with a null parent",
            json!({"sessionID": "s", "messageID": "m-1", "info": info("assistant", Value::Null)}),
        ),
        (
            "assistant with a parent",
            json!({"sessionID": "s", "messageID": "m-1", "info": info("assistant", json!("m-0"))}),
        ),
        (
            "system info",
            json!({"sessionID": "s", "messageID": "m-1", "info": {"id": "m-1", "role": "system"}}),
        ),
        ("no info", json!({"sessionID": "s", "messageID": "m-1"})),
    ] {
        let properties = adapted(properties);
        let decoded = serde_json::from_value::<EventMessageRemovedProperties>(properties.clone());
        assert!(
            decoded.is_ok(),
            "{label}: {decoded:?} properties={properties}"
        );
        let decoded = decoded.unwrap();
        assert_eq!(decoded.message_id, "m-1", "{label}");
        assert_eq!(decoded.session_id, "s", "{label}");
    }
}

/// SDV for the removal payload shape.
/// # Brief
/// The user structure drops the unknown `parentID`; the assistant structure keeps a parent it names
/// and drops the `null` placeholder.
#[test]
fn sdv_removed_rewrites_parent_id_per_role() {
    let properties = adapted(json!({
        "sessionID": "s",
        "messageID": "m-1",
        "info": info("user", json!("m-0")),
    }));
    assert!(properties["info"].get("parentID").is_none(), "{properties}");

    let properties = adapted(json!({
        "sessionID": "s",
        "messageID": "m-1",
        "info": info("assistant", Value::Null),
    }));
    assert!(properties["info"].get("parentID").is_none(), "{properties}");

    let properties = adapted(json!({
        "sessionID": "s",
        "messageID": "m-1",
        "info": info("assistant", json!("m-0")),
    }));
    assert_eq!(properties["info"]["parentID"], json!("m-0"), "{properties}");

    // 其余字段保持原样，客户端据此展示被移除消息的角色。
    assert_eq!(
        properties["info"]["role"],
        json!("assistant"),
        "{properties}"
    );
    assert_eq!(
        properties["info"]["time"]["created"],
        json!(1.0),
        "{properties}"
    );
}

/// SDV for the whole frame.
/// # Brief
/// The frame produced by the shared data conversion carries the converted properties in both the
/// direct and the workspace envelope.
#[test]
fn sdv_removed_frame_carries_converted_properties() {
    let envelope = event(
        "message.removed",
        json!({"sessionID": "s", "messageID": "m-1", "info": info("user", Value::Null)}),
    );
    for global in [false, true] {
        let frame = data::convert(&envelope, "journal:1", None, global, Some(removed)).unwrap();
        assert_eq!(frame.event, "message.removed");
        let payload = if global {
            &frame.data["payload"]
        } else {
            &frame.data
        };
        assert_eq!(payload["type"], json!("message.removed"));
        assert!(payload["properties"]["info"].get("parentID").is_none());
        let decoded =
            serde_json::from_value::<EventMessageRemovedProperties>(payload["properties"].clone());
        assert!(decoded.is_ok(), "{decoded:?} payload={payload}");
    }
}
