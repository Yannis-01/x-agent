use crate::{
    ClientError, Event, SessionSnapshot, sse::SseSubscription, transport::LoopbackTransport,
};
use core_contracts::{Durability, EventCursor, SessionId, sse_event::parse_event_cursor};
use http::Method;
use serde_json::Value;

pub(crate) struct BusSubscription {
    stream: SseSubscription,
    session: SessionId,
    epoch: String,
    source_high: u64,
    sequence: u64,
    stream_sequence: i64,
}

impl BusSubscription {
    pub(crate) async fn open(
        transport: &LoopbackTransport,
        session: &SessionId,
    ) -> Result<(Self, SessionSnapshot), ClientError> {
        let scope = format!(
            "session_id={}",
            super::super::client::encode(session.as_str())
        );
        let stream = SseSubscription::new(
            transport
                .open_sse(&format!("/api/v1/event?{scope}"))
                .await?,
        );
        let snapshot: Value = transport
            .json(
                Method::GET,
                &format!("/api/v1/event/snapshot?{scope}"),
                None,
            )
            .await?;
        let epoch = text(&snapshot, "epoch")?.to_owned();
        let cursor = text(&snapshot, "last_event_id")?;
        let (identity, sequence) = parse_event_cursor(cursor)
            .ok_or(ClientError::Protocol("invalid event bus snapshot cursor"))?;
        if identity != epoch {
            return Err(ClientError::Protocol(
                "snapshot epoch does not match its cursor",
            ));
        }
        let source_high = integer(&snapshot, "source_sequence")?;
        let sessions = snapshot["state"]["sessions"]
            .as_array()
            .ok_or(ClientError::Protocol("missing snapshot sessions"))?;
        if sessions.len() != 1 {
            return Err(ClientError::Protocol(
                "snapshot does not match requested Session",
            ));
        }
        let state: SessionSnapshot =
            serde_json::from_value(sessions[0]["snapshot"].clone()).map_err(ClientError::Decode)?;
        let state = crate::wire::validate_snapshot(state, session)?;
        Ok((
            Self {
                stream,
                session: session.clone(),
                epoch,
                source_high,
                sequence,
                stream_sequence: 0,
            },
            state,
        ))
    }

    pub(super) async fn next_event(&mut self) -> Result<Option<Event>, ClientError> {
        loop {
            let Some(message) = self.stream.next_message().await? else {
                return Ok(None);
            };
            let envelope: Value =
                serde_json::from_slice(&message.data).map_err(ClientError::Decode)?;
            let kind = std::str::from_utf8(&message.event_type)
                .map_err(|_| ClientError::Protocol("invalid SSE event type"))?;
            match kind {
                "server.connected" => {
                    if text(&envelope, "epoch")? != self.epoch {
                        return Err(ClientError::EventStateResetRequired);
                    }
                    continue;
                }
                "server.heartbeat" => continue,
                "server.replay_truncated" => return Err(ClientError::EventStateResetRequired),
                _ => {}
            }
            if text(&envelope, "type")? != kind {
                return Err(ClientError::Protocol("SSE event type mismatch"));
            }
            let properties = &envelope["properties"];
            if properties["sessionID"].as_str() != Some(self.session.as_str()) {
                continue;
            }
            if kind == "session.deleted" {
                return Err(ClientError::EventStateResetRequired);
            }
            if matches!(kind, "message.part.delta" | "message.part.updated") {
                if message.id.is_some() {
                    return Err(ClientError::Protocol(
                        "transient event carries a durable cursor",
                    ));
                }
                let payload = if kind == "message.part.delta" {
                    serde_json::json!({"text":properties["text"],"token_index":properties["token_index"],"turn_state_version":properties["turn_state_version"]})
                } else {
                    serde_json::json!({"operation":properties["operation"],"phase":properties["phase"]})
                };
                self.stream_sequence = self
                    .stream_sequence
                    .checked_add(1)
                    .ok_or(ClientError::Protocol("stream sequence exhausted"))?;
                return Ok(Some(Event {
                    event_id: format!(
                        "{}:{}:{}",
                        text(properties, "attemptID")?,
                        text(properties, "turnID")?,
                        integer(properties, "streamSequence")?
                    ),
                    event_type: if kind == "message.part.delta" {
                        "Token"
                    } else {
                        "ToolProgress"
                    }
                    .into(),
                    event_version: 1,
                    durability: Durability::Transient,
                    session_id: self.session.clone(),
                    turn_id: Some(text(properties, "turnID")?.into()),
                    sequence: None,
                    stream_sequence: Some(self.stream_sequence),
                    cursor: None,
                    payload: Some(payload),
                    payload_digest: None,
                    occurred_at: text(properties, "occurredAt")?.into(),
                }));
            }
            let raw_id = message
                .id
                .as_deref()
                .and_then(|id| std::str::from_utf8(id).ok())
                .ok_or(ClientError::Protocol("durable event has no SSE id"))?;
            if envelope["id"].as_str() != Some(raw_id) {
                return Err(ClientError::Protocol("event bus SSE id mismatch"));
            }
            let (epoch, sequence) = parse_event_cursor(raw_id)
                .ok_or(ClientError::Protocol("invalid event bus cursor"))?;
            if epoch != self.epoch {
                return Err(ClientError::EventStateResetRequired);
            }
            if sequence <= self.sequence {
                continue;
            }
            self.sequence = sequence;
            let source = integer(&envelope, "sourceSequence")?;
            if source <= self.source_high {
                continue;
            }
            self.source_high = source;
            if properties.get("sessionSequence").is_none() {
                continue;
            }
            let sequence = i64::try_from(integer(properties, "sessionSequence")?)
                .map_err(|_| ClientError::Protocol("invalid business sequence"))?;
            let cursor = EventCursor::new(self.session.clone(), sequence)
                .map_err(|_| ClientError::Protocol("invalid business cursor"))?;
            let event_version = u32::try_from(integer(properties, "eventVersion")?)
                .ok()
                .filter(|version| *version != 0)
                .ok_or(ClientError::Protocol("invalid business event version"))?;
            return Ok(Some(Event {
                event_id: text(properties, "eventID")?.into(),
                event_type: text(properties, "eventType")?.into(),
                event_version,
                durability: Durability::Durable,
                session_id: self.session.clone(),
                turn_id: properties["turnID"].as_str().map(str::to_owned),
                sequence: Some(sequence),
                stream_sequence: None,
                cursor: Some(cursor),
                payload: if properties["payloadPresent"].as_bool() == Some(false) {
                    None
                } else {
                    properties.get("payload").cloned()
                },
                payload_digest: properties["payloadDigest"].as_str().map(str::to_owned),
                occurred_at: text(properties, "occurredAt")?.into(),
            }));
        }
    }
}

fn text<'a>(value: &'a Value, key: &str) -> Result<&'a str, ClientError> {
    value[key]
        .as_str()
        .filter(|value| !value.is_empty())
        .ok_or(ClientError::Protocol(
            "event bus field is missing or invalid",
        ))
}

fn integer(value: &Value, key: &str) -> Result<u64, ClientError> {
    value[key]
        .as_u64()
        .or_else(|| {
            value[key].as_str().and_then(|text| {
                let number = text.parse::<u64>().ok()?;
                (number.to_string() == text).then_some(number)
            })
        })
        .ok_or(ClientError::Protocol("event bus integer is invalid"))
}
