use agent_wire::{CreateSessionRequest, ErrorResponse, EventEnvelope, SubmitTurnRequest};
use serde_json::{Value, json};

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
