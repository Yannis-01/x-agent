//! MCP 事件帧翻译的单元测试；由 `src/plugin/sdk_event_adapter/conversions/mcp.rs` 挂入。

use super::*;
use core_contracts::sse_event::EnvelopeVisibility;
use serde_json::json;

fn envelope(event_type: &str, properties: serde_json::Value) -> PublicEventEnvelope {
    let mut envelope = PublicEventEnvelope::new(
        "0192f0a1-7c3b-7cc8-9d2e-5a4f1b0c8e31",
        event_type,
        "2026-12-17T00:00:00.010Z",
        properties,
    );
    envelope.visibility = EnvelopeVisibility::Public;
    envelope.session_id = Some("s1".into());
    envelope
}

#[test]
fn elicitation_request_renames_fields_and_uses_envelope_session() {
    let event = envelope(
        "mcp/elicitation.requested",
        json!({
            "session_id": "ignored",
            "server_name": "docs",
            "elicitation_id": "el-1",
            "mode": "text",
            "message": "请填写",
            "requested_schema": {"type": "object"},
        }),
    );
    let (sdk_type, properties) = elicitation_request(&event)
        .unwrap()
        .expect("adapter applies")
        .into_parts();
    assert_eq!(sdk_type, "mcp.elicitation_request");
    assert_eq!(
        properties,
        json!({
            "serverName": "docs",
            "sessionID": "s1",
            "mode": "text",
            "message": "请填写",
            "elicitationId": "el-1",
            "requestedSchema": {"type": "object"},
        }),
    );
}

#[test]
fn elicitation_request_omits_absent_optional_fields_and_session() {
    let mut event = envelope(
        "mcp/elicitation.requested",
        json!({
            "server_name": "docs",
            "elicitation_id": "el-2",
            "mode": "url",
            "message": "请打开",
            "url": "https://example.com",
        }),
    );
    event.session_id = None;
    let (sdk_type, properties) = elicitation_request(&event)
        .unwrap()
        .expect("adapter applies")
        .into_parts();
    assert_eq!(sdk_type, "mcp.elicitation_request");
    assert_eq!(
        properties,
        json!({
            "serverName": "docs",
            "mode": "url",
            "message": "请打开",
            "elicitationId": "el-2",
            "url": "https://example.com",
        }),
    );
}

#[test]
fn elicitation_completed_keeps_session_and_omits_outcome_and_content() {
    let event = envelope(
        "mcp/elicitation.completed",
        json!({
            "session_id": "s1",
            "server_name": "docs",
            "elicitation_id": "el-3",
            "outcome": "accept",
            "content": "不外发的字段",
        }),
    );
    let (sdk_type, properties) = elicitation_completed(&event)
        .unwrap()
        .expect("adapter applies")
        .into_parts();
    assert_eq!(sdk_type, "mcp.elicitation_complete");
    assert_eq!(
        properties,
        json!({
            "serverName": "docs",
            "elicitationId": "el-3",
            "sessionID": "s1",
        }),
    );
}

#[test]
fn tools_changed_keeps_session_and_omits_tool_count() {
    let mut event = envelope(
        "mcp/tools.changed",
        json!({"server_name": "docs", "tool_count": 3}),
    );
    event.workspace = Some("/w".into());
    let (sdk_type, properties) = tools_changed(&event)
        .unwrap()
        .expect("adapter applies")
        .into_parts();
    assert_eq!(sdk_type, "mcp.tools.changed");
    assert_eq!(properties, json!({"server": "docs", "sessionID": "s1"}));
}

#[test]
fn form_requests_keep_schema_and_session() {
    for schema in [json!({"type": "object"}), json!(false), json!(["a"])] {
        let event = envelope(
            "mcp/elicitation.requested",
            json!({
                "server_name": "docs",
                "elicitation_id": "el-4",
                "mode": "form",
                "message": "请填写",
                "requested_schema": schema,
            }),
        );
        let (kind, properties) = elicitation_request(&event).unwrap().unwrap().into_parts();
        assert_eq!(kind, "mcp.elicitation_request");
        assert_eq!(properties["sessionID"], "s1");
        assert_eq!(properties["requestedSchema"], schema);
    }
}

#[test]
fn mcp_frames_preserve_optional_session_on_both_streams() {
    use crate::plugin::sdk_event_adapter::conversions::convert;
    use core_wire::events::event::Event;
    use sdk_integration_contracts::services::sse_output::SseOutputFrame;

    for mut event in [
        envelope(
            "mcp/elicitation.requested",
            json!({"server_name":"docs","elicitation_id":"e","mode":"form","message":"confirm"}),
        ),
        envelope(
            "mcp/elicitation.completed",
            json!({"server_name":"docs","elicitation_id":"e"}),
        ),
        envelope("mcp/tools.changed", json!({"server_name":"docs"})),
    ] {
        for session_id in [Some("s1"), None] {
            event.session_id = session_id.map(String::from);
            for global in [false, true] {
                let frame = convert(&SseOutputFrame::Data {
                    event: event.clone(),
                    fact_id: "journal:1".into(),
                    parent_session_id: None,
                    global,
                })
                .unwrap();
                let payload = if global {
                    &frame.data["payload"]
                } else {
                    &frame.data
                };
                if let Some(id) = session_id {
                    assert_eq!(payload["properties"]["sessionID"], id);
                } else {
                    assert!(payload["properties"].get("sessionID").is_none());
                }
                let typed = serde_json::from_value::<Event>(payload.clone()).unwrap();
                assert_eq!(
                    serde_json::to_value(typed).unwrap()["properties"],
                    payload["properties"]
                );
            }
        }
    }
}
