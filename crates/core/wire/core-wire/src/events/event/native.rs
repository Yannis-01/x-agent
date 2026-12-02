use serde::{Deserialize, Deserializer, Serialize, Serializer, ser::SerializeMap};
use serde_json::Value;

#[derive(Serialize)]
pub struct EventView {
    pub event_id: String,
    pub event_type: String,
    pub event_version: i64,
    pub session_id: String,
    pub turn_id: Option<String>,
    pub sequence: i64,
    pub cursor: String,
    pub durability: &'static str,
    pub payload_json: Option<String>,
    pub payload_digest: String,
    pub occurred_at: String,
}

#[derive(Clone, Debug, Deserialize)]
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

impl Serialize for EventEnvelope {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut envelope = serializer.serialize_map(None)?;
        envelope.serialize_entry("event_id", &self.event_id)?;
        envelope.serialize_entry("event_type", &self.event_type)?;
        envelope.serialize_entry("event_version", &self.event_version)?;
        envelope.serialize_entry("durability", &self.durability)?;
        envelope.serialize_entry("session_id", &self.session_id)?;
        envelope.serialize_entry("turn_id", &self.turn_id)?;
        envelope.serialize_entry("occurred_at", &self.occurred_at)?;
        if let Some(payload) = &self.payload {
            envelope.serialize_entry("payload", payload)?;
        } else if let Some(legacy) = &self.payload_json {
            let payload: Value = serde_json::from_str(legacy).map_err(serde::ser::Error::custom)?;
            envelope.serialize_entry("payload", &payload)?;
        }
        match self.durability {
            EventDurability::Durable => {
                envelope.serialize_entry("sequence", &self.sequence)?;
                envelope.serialize_entry("cursor", &self.cursor)?;
            }
            EventDurability::Transient => {
                envelope.serialize_entry("stream_sequence", &self.stream_sequence)?;
            }
        }
        envelope.end()
    }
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
