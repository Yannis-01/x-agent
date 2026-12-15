//! The id and the timestamp of a `todo.updated` envelope, and the envelope's
//! fixed fields.

use super::*;
use crate::{EVENT_SOURCE, TaskListEvent, TodoUpdated, TodoUpdatedItem, TodoUpdatedProperties};
use core_domain_events::EventVisibility;

const EVENT_ID: &str = "0192f0a1-7c3b-7cc8-9d2e-5a4f1b0c8e21";
const TIMESTAMP: &str = "2026-12-08T02:08:00.407Z";

fn properties(session_id: &str) -> TodoUpdatedProperties {
    TodoUpdatedProperties {
        session_id: session_id.into(),
        todos: vec![TodoUpdatedItem {
            id: None,
            content: "write the report".into(),
            status: "pending".into(),
            priority: "medium".into(),
            created_by: None,
            owner: None,
        }],
    }
}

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
fn envelope_has_a_fixed_source_visibility_and_the_given_session() {
    let event = TodoUpdated::envelope(
        EVENT_ID.into(),
        TIMESTAMP.into(),
        "session-1",
        properties("session-1"),
    );
    assert_eq!(event.r#type, "todo.updated");
    assert_eq!(event.source.as_deref(), Some(EVENT_SOURCE));
    assert_eq!(event.source.as_deref(), Some("tool-task-list"));
    assert_eq!(event.visibility, EventVisibility::Public);
    assert_eq!(event.session_id.as_deref(), Some("session-1"));
    assert_eq!(event.uuid, EVENT_ID);
    assert_eq!(event.timestamp, TIMESTAMP);
    assert_eq!(event.properties.todos.len(), 1);
}

#[test]
fn envelope_keeps_business_fields_under_properties() {
    let json = serde_json::to_value(TodoUpdated::envelope(
        EVENT_ID.into(),
        TIMESTAMP.into(),
        "session-1",
        properties("session-1"),
    ))
    .unwrap();
    assert_eq!(json["type"], "todo.updated");
    assert_eq!(json["source"], "tool-task-list");
    assert_eq!(json["visibility"], "public");
    assert_eq!(json["session_id"], "session-1");
    assert_eq!(json["properties"]["sessionID"], "session-1");
    assert_eq!(
        json["properties"]["todos"][0]["content"],
        "write the report"
    );
    assert!(
        json.get("sessionID").is_none(),
        "business fields stay inside"
    );
}
