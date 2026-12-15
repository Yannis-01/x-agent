//! The id and the timestamp of a `question.*` envelope, and the envelope's
//! fixed fields.

use super::*;
use crate::question::{
    EVENT_SOURCE, QuestionAsked, QuestionAskedProperties, QuestionEvent, QuestionRejected,
    QuestionRejectedProperties, QuestionReplied, QuestionRepliedProperties,
};
use core_domain_events::EventVisibility;

const EVENT_ID: &str = "0192f0a1-7c3b-7cc8-9d2e-5a4f1b0c8e21";
const TIMESTAMP: &str = "2026-12-08T02:08:00.407Z";

fn asked() -> QuestionAskedProperties {
    QuestionAskedProperties {
        timestamp: 1,
        id: "request-1".into(),
        session_id: "session-1".into(),
        questions: Vec::new(),
        tool: None,
        agent_id: None,
        agent_name: None,
        agent_color: None,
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
fn envelopes_have_a_fixed_source_visibility_and_the_given_session() {
    let event = QuestionAsked::envelope(EVENT_ID.into(), TIMESTAMP.into(), "session-1", asked());
    assert_eq!(event.r#type, "question.asked");
    assert_eq!(event.source.as_deref(), Some(EVENT_SOURCE));
    assert_eq!(event.source.as_deref(), Some("tool-ask-user"));
    assert_eq!(event.visibility, EventVisibility::Public);
    assert_eq!(event.session_id.as_deref(), Some("session-1"));
    assert_eq!(event.uuid, EVENT_ID);
    assert_eq!(event.timestamp, TIMESTAMP);

    let replied = QuestionReplied::envelope(
        EVENT_ID.into(),
        TIMESTAMP.into(),
        "session-1",
        QuestionRepliedProperties {
            timestamp: 1,
            session_id: "session-1".into(),
            request_id: "request-1".into(),
            answers: Vec::new(),
        },
    );
    assert_eq!(replied.r#type, "question.replied");
    assert_eq!(replied.source.as_deref(), Some(EVENT_SOURCE));
    assert_eq!(replied.visibility, EventVisibility::Public);

    let rejected = QuestionRejected::envelope(
        EVENT_ID.into(),
        TIMESTAMP.into(),
        "session-1",
        QuestionRejectedProperties {
            timestamp: 1,
            session_id: "session-1".into(),
            request_id: "request-1".into(),
            reason: None,
        },
    );
    assert_eq!(rejected.r#type, "question.rejected");
    assert_eq!(rejected.source.as_deref(), Some(EVENT_SOURCE));
    assert_eq!(rejected.visibility, EventVisibility::Public);
}

#[test]
fn envelope_keeps_business_fields_under_properties() {
    let json = serde_json::to_value(QuestionAsked::envelope(
        EVENT_ID.into(),
        TIMESTAMP.into(),
        "session-1",
        asked(),
    ))
    .unwrap();
    assert_eq!(json["type"], "question.asked");
    assert_eq!(json["source"], "tool-ask-user");
    assert_eq!(json["visibility"], "public");
    assert_eq!(json["session_id"], "session-1");
    assert_eq!(json["properties"]["sessionID"], "session-1");
    assert_eq!(json["properties"]["id"], "request-1");
    assert!(
        json.get("sessionID").is_none(),
        "business fields stay inside"
    );
}
