use core_wire::updates::UpdateFrame;
use core_wire::{CreateSessionRequest, ErrorResponse, EventEnvelope, SubmitTurnRequest};
use serde_json::{Value, json};

#[test]
fn update_progress_decodes_json_numbers_in_any_field_order() {
    for (number, expected) in [("12.5", 12.5), ("1e1", 10.0), ("0", 0.0)] {
        let frame = format!(r#"{{"percent":{number},"downloaded":1,"total":8,"type":"progress"}}"#);
        assert_eq!(
            serde_json::from_str::<UpdateFrame>(&frame).unwrap(),
            UpdateFrame::Progress {
                percent: expected,
                downloaded: 1,
                total: 8,
            }
        );
    }
    for invalid in [
        r#""12.5""#,
        "null",
        "{}",
        r#"{"$serde_json::private::Number":"12.5"}"#,
        "1e999",
    ] {
        let frame =
            format!(r#"{{"type":"progress","percent":{invalid},"downloaded":1,"total":8}}"#);
        assert!(
            serde_json::from_str::<UpdateFrame>(&frame).is_err(),
            "{frame}"
        );
    }
    let invalid_tag = r#"{"type":{"progress":null},"percent":12.5,"downloaded":1,"total":8}"#;
    assert!(serde_json::from_str::<UpdateFrame>(invalid_tag).is_err());
}

#[test]
fn commands_omit_absent_fields_and_reject_unknown_inputs() {
    let command: CreateSessionRequest = serde_json::from_value(json!({
        "request_id": "r", "idempotency_key": "k", "title": "session"
    }))
    .unwrap();
    let encoded = serde_json::to_value(command).unwrap();
    assert!(encoded.get("session_id").is_none());
    assert_eq!(encoded["request_id"], "r");
    assert!(
        serde_json::from_value::<SubmitTurnRequest>(json!({
            "request_id": "r", "idempotency_key": "k", "input": "hello", "unexpected": true
        }))
        .is_err()
    );
}

#[test]
fn event_payload_distinguishes_json_null_from_an_absent_field() {
    let mut value = json!({
        "event_id": "e", "event_type": "TurnCompleted", "event_version": 1,
        "durability": "durable", "session_id": "s", "sequence": 1,
        "cursor": "s:1", "occurred_at": "2026-11-26T00:00:00Z"
    });
    let absent: EventEnvelope = serde_json::from_value(value.clone()).unwrap();
    assert_eq!(absent.payload, None);
    assert!(
        serde_json::to_value(absent)
            .unwrap()
            .get("payload")
            .is_none()
    );
    value["payload"] = Value::Null;
    let explicit: EventEnvelope = serde_json::from_value(value).unwrap();
    assert_eq!(explicit.payload, Some(Value::Null));
    assert_eq!(
        serde_json::to_value(explicit).unwrap()["payload"],
        Value::Null
    );
}

#[test]
fn error_status_overrides_keep_the_same_public_identity_and_retry_fields() {
    let value = serde_json::to_value(
        ErrorResponse::new("permission_denied", "denied", false)
            .with_status(401_u16)
            .with_request_id("r"),
    )
    .unwrap();
    assert_eq!(value["type"], "https://codeagent/errors/permission_denied");
    assert_eq!(value["status"], 401);
    assert_eq!(value["request_id"], "r");
    assert_eq!(value["retryable"], false);
    assert!(value["retry_after"].is_null());
}

#[test]
fn serialized_durable_and_transient_envelopes_match_their_schema_fields() {
    let cases = [
        (
            "durable",
            "sequence",
            "cursor",
            include_str!(
                "../../../../../contracts/schemas/codeagent/v1/common/DurableEvent.schema.json"
            ),
        ),
        (
            "transient",
            "stream_sequence",
            "unused",
            include_str!(
                "../../../../../contracts/schemas/codeagent/v1/common/TransientSignal.schema.json"
            ),
        ),
    ];
    for (durability, sequence, cursor, schema) in cases {
        let mut value = json!({"event_id":"e", "event_type":"TurnCompleted", "event_version":1,
            "durability":durability, "session_id":"s", "occurred_at":"2026-11-27T00:00:00Z", "payload":null});
        value[sequence] = json!(1);
        if cursor == "cursor" {
            value[cursor] = json!("s:1");
        }
        let event: EventEnvelope = serde_json::from_value(value.clone()).unwrap();
        let encoded = serde_json::to_value(event).unwrap();
        let schema: Value = serde_json::from_str(schema).unwrap();
        for key in encoded.as_object().unwrap().keys() {
            assert!(
                schema["properties"].get(key).is_some(),
                "additional field {key}"
            );
        }
        for required in schema["required"].as_array().unwrap() {
            assert!(encoded.get(required.as_str().unwrap()).is_some());
        }
        assert_eq!(
            encoded["durability"],
            schema["properties"]["durability"]["const"]
        );
        assert_eq!(encoded["payload"], Value::Null);
        assert_eq!(encoded[sequence], 1);
        assert!(encoded.get("payload_json").is_none());
        assert!(encoded.get("payload_digest").is_none());
        if durability == "durable" {
            assert!(encoded.get("stream_sequence").is_none());
        } else {
            assert!(encoded.get("sequence").is_none());
            assert!(encoded.get("cursor").is_none());
        }
    }
}

#[test]
fn legacy_projection_payload_is_normalized_when_encoded_for_public_transport() {
    let event: EventEnvelope = serde_json::from_value(json!({
        "event_id":"e", "event_type":"x", "event_version":1, "durability":"durable",
        "session_id":"s", "sequence":1, "cursor":"s:1", "occurred_at":"2026-11-27T00:00:00Z",
        "payload_json":"{\"answer\":42}", "payload_digest":"legacy-only"
    }))
    .unwrap();
    let encoded = serde_json::to_value(event).unwrap();
    assert_eq!(encoded["payload"], json!({"answer":42}));
    assert!(encoded.get("payload_json").is_none());
    assert!(encoded.get("payload_digest").is_none());
}
