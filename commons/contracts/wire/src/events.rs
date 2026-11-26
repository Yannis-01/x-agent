//! Raw event envelopes; session binding and replay policy are validated by consumers.

use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct EventEnvelope {
    pub event_id: String,
    pub event_type: String,
    pub event_version: u32,
    pub durability: EventDurability,
    pub session_id: String,
    pub turn_id: Option<String>,
    pub sequence: Option<i64>,
    pub stream_sequence: Option<i64>,
    pub cursor: Option<String>,
    #[serde(
        default,
        deserialize_with = "present_payload",
        skip_serializing_if = "Option::is_none"
    )]
    pub payload: Option<Value>,
    pub payload_json: Option<String>,
    pub payload_digest: Option<String>,
    pub occurred_at: String,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum EventDurability {
    Durable,
    Transient,
}

fn present_payload<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<Value>, D::Error> {
    Value::deserialize(deserializer).map(Some)
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct EventPage {
    pub session_id: String,
    pub events: Vec<EventEnvelope>,
    pub next_cursor: Option<String>,
    pub has_more: bool,
}
