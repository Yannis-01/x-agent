//! 信封外层的生成约束：UUIDv7 布局标识、RFC3339 毫秒时间与进程级事件的固定字段。

use super::*;
use core_domain_events::EventVisibility;

#[test]
fn event_ids_are_written_like_a_uuid_and_increase() {
    let first = now_event_id();
    let second = now_event_id();
    for id in [&first, &second] {
        let lengths: Vec<usize> = id.split('-').map(str::len).collect();
        assert_eq!(lengths, [8, 4, 4, 4, 12], "{id}");
        assert!(
            id.chars().all(|c| c.is_ascii_hexdigit() || c == '-'),
            "{id}"
        );
        assert_eq!(&id[14..15], "7", "{id}");
        assert!(matches!(&id[19..20], "8" | "9" | "a" | "b"), "{id}");
    }
    assert!(second > first, "{first} {second}");
}

#[test]
fn a_hundred_ids_generated_in_a_rush_are_distinct() {
    let ids: Vec<String> = (0_u16..100).map(|_| now_event_id()).collect();
    let unique: std::collections::BTreeSet<String> = ids.into_iter().collect();
    assert_eq!(unique.len(), 100);
}

#[test]
fn timestamps_are_rfc3339_in_utc_to_the_millisecond() {
    assert_eq!(format_rfc3339_ms(0), "1970-01-01T00:00:00.000Z");
    assert_eq!(
        format_rfc3339_ms(1_709_164_800_000),
        "2024-02-29T00:00:00.000Z"
    );
    assert_eq!(
        format_rfc3339_ms(1_796_695_680_407),
        "2026-12-08T02:08:00.407Z"
    );
    let now = now_rfc3339();
    assert_eq!(now.len(), 24, "{now}");
    assert!(now.ends_with('Z'), "{now}");
}

#[test]
fn envelopes_carry_public_visibility_and_process_level_routing() {
    let event = envelope(
        "global.config.updated",
        serde_json::json!({"info":{},"patch":{}}),
    );
    assert_eq!(event.r#type, "global.config.updated");
    assert_eq!(event.source.as_deref(), Some(SOURCE));
    assert_eq!(event.source.as_deref(), Some("configuration-and-feature-flags"));
    assert_eq!(event.visibility, EventVisibility::Public);
    // 进程级事实：外层不带会话与工作区，路由交给全局发送范围。
    assert!(event.session_id.is_none());
    assert!(event.workspace.is_none());
    assert_eq!(event.uuid.len(), 36);
    assert_eq!(event.timestamp.len(), 24);
    assert_eq!(event.properties, serde_json::json!({"info":{},"patch":{}}));
}

#[test]
fn business_fields_stay_inside_properties() {
    let json = serde_json::to_value(envelope(
        "global.config.updated",
        serde_json::json!({"info":{"verbose":true},"patch":{}}),
    ))
    .unwrap();
    assert_eq!(json["type"], "global.config.updated");
    assert_eq!(json["source"], "configuration-and-feature-flags");
    assert_eq!(json["visibility"], "public");
    assert_eq!(json["properties"]["info"]["verbose"], true);
    assert!(
        json.get("session_id").is_none() && json.get("workspace").is_none(),
        "process-level envelopes carry neither routing key"
    );
}
