//! 事件标识和时间的生成规则。

use super::*;

#[test]
fn event_ids_are_time_ordered_and_use_the_uuid_string_format() {
    let first = now_event_id();
    let second = now_event_id();
    for id in [&first, &second] {
        assert_eq!(id.len(), 36, "UUID string format");
        assert_eq!(&id[14..15], "7", "version nibble of a time-ordered id");
        assert!(matches!(&id[19..20], "8" | "9" | "a" | "b"), "variant bits");
        assert!(
            id.bytes()
                .enumerate()
                .all(|(i, b)| matches!(i, 8 | 13 | 18 | 23) && b == b'-'
                    || !matches!(i, 8 | 13 | 18 | 23) && b.is_ascii_hexdigit()),
            "only hex digits and dashes"
        );
    }
    assert!(second > first, "ids increase with generation order");
}

#[test]
fn timestamps_are_rfc3339_utc_with_milliseconds() {
    assert_eq!(format_rfc3339_ms(0), "1970-01-01T00:00:00.000Z");
    assert_eq!(format_rfc3339_ms(86_399_999), "1970-01-01T23:59:59.999Z");
    assert_eq!(
        format_rfc3339_ms(951_782_400_000),
        "2000-02-29T00:00:00.000Z"
    );
    assert_eq!(
        format_rfc3339_ms(1_709_164_800_000),
        "2024-02-29T00:00:00.000Z"
    );
    assert_eq!(
        format_rfc3339_ms(1_796_695_680_407),
        "2026-12-08T02:08:00.407Z"
    );
}

#[test]
fn envelope_carries_source_and_session() {
    let event = envelope("agent-runtime/agent.created", "session-1", 7_u8);
    assert_eq!(event.r#type, "agent-runtime/agent.created");
    assert_eq!(event.source.as_deref(), Some(SOURCE));
    assert_eq!(event.session_id.as_deref(), Some("session-1"));
    assert_eq!(event.version, "v1");
    assert_eq!(event.properties, 7);
    assert_eq!(event.timestamp.len(), 24);
}
