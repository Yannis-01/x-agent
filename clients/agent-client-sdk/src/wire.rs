//! 服务端 JSON 与共享客户端事件模型之间的适配。

use crate::{ClientError, Event, EventPage, SessionRecoveryState, SessionSnapshot};
use agent_contracts::{Durability, EventCursor, SessionId};
use serde::{Deserialize, Deserializer};
use serde_json::Value;

pub(crate) fn is_lower_hex_digest(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || matches!(byte, b'a'..=b'f'))
}

/// 声明可省略字段时，字段出现就必须是指定类型的值。
pub(crate) fn present<'de, D: Deserializer<'de>, T: Deserialize<'de>>(
    value: D,
) -> Result<Option<T>, D::Error> {
    T::deserialize(value).map(Some)
}

pub(crate) fn validate_snapshot(
    snapshot: SessionSnapshot,
    session: &SessionId,
) -> Result<SessionSnapshot, ClientError> {
    if snapshot.session_id != session.as_str()
        || snapshot.last_sequence < 0
        || snapshot.state_version < 0
    {
        return Err(ClientError::Protocol(
            "snapshot has invalid Session identity or version",
        ));
    }
    if let Some(recovery) = &snapshot.recovery {
        let matches_state = match recovery.state {
            SessionRecoveryState::RecoveryError => snapshot.state == "RecoveryError",
            SessionRecoveryState::Recovering => snapshot.state == "Recovering",
            SessionRecoveryState::Active => {
                matches!(snapshot.state.as_str(), "Active" | "Idle" | "Archived")
            }
        };
        if recovery.revision <= 0
            || recovery.sequence.is_some_and(|sequence| sequence < 0)
            || recovery.issue_code.is_empty()
            || !matches_state
            || (recovery.state != SessionRecoveryState::Active
                && (snapshot.last_sequence != 0
                    || snapshot.snapshot_id.is_some()
                    || snapshot.snapshot_json.is_some()
                    || snapshot.schema_version.is_some()))
        {
            return Err(ClientError::Protocol("invalid Session recovery projection"));
        }
    }
    Ok(snapshot)
}

#[derive(Deserialize)]
pub(crate) struct WireEvent {
    event_id: String,
    event_type: String,
    event_version: u32,
    durability: WireDurability,
    session_id: String,
    turn_id: Option<String>,
    sequence: Option<i64>,
    stream_sequence: Option<i64>,
    cursor: Option<String>,
    #[serde(default, deserialize_with = "present_payload")]
    payload: Option<Value>,
    payload_json: Option<String>,
    payload_digest: Option<String>,
    occurred_at: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum WireDurability {
    Durable,
    Transient,
}

fn present_payload<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<Value>, D::Error> {
    Value::deserialize(deserializer).map(Some)
}

impl WireEvent {
    pub(crate) fn validate(self, session: &SessionId) -> Result<Event, ClientError> {
        if self.session_id != session.as_str() {
            return Err(ClientError::Protocol(
                "event belongs to a different Session",
            ));
        }
        if self.event_id.is_empty() || self.event_type.is_empty() || self.event_version == 0 {
            return Err(ClientError::Protocol(
                "event identity and version must be present",
            ));
        }
        let cursor = self.cursor.as_deref().map(parse_cursor).transpose()?;
        let durability = match self.durability {
            WireDurability::Durable
                if self.stream_sequence.is_none()
                    && self.sequence.is_some_and(|value| value > 0)
                    && cursor.as_ref().is_some_and(|cursor| {
                        cursor.session_id() == session && Some(cursor.sequence()) == self.sequence
                    }) =>
            {
                Durability::Durable
            }
            WireDurability::Transient
                if cursor.is_none()
                    && self.sequence.is_none()
                    && self.stream_sequence.is_some_and(|value| value >= 0) =>
            {
                Durability::Transient
            }
            _ => {
                return Err(ClientError::Protocol(
                    "event uses an invalid sequence or cursor",
                ));
            }
        };
        // 兼容现有投影的 payload_json，同时保留新 Envelope 的 JSON null。
        let payload = match (self.payload, self.payload_json) {
            (Some(payload), _) => Some(payload),
            (None, Some(json)) => Some(serde_json::from_str(&json).map_err(ClientError::Decode)?),
            (None, None) => None,
        };
        Ok(Event {
            event_id: self.event_id,
            event_type: self.event_type,
            event_version: self.event_version,
            durability,
            session_id: session.clone(),
            turn_id: self.turn_id,
            sequence: self.sequence,
            stream_sequence: self.stream_sequence,
            cursor,
            payload,
            payload_digest: self.payload_digest,
            occurred_at: self.occurred_at,
        })
    }
}

#[derive(Deserialize)]
pub(crate) struct WirePage {
    session_id: String,
    events: Vec<WireEvent>,
    next_cursor: Option<String>,
    has_more: bool,
}

impl WirePage {
    pub(crate) fn validate(
        self,
        after: &EventCursor,
        limit: usize,
    ) -> Result<EventPage, ClientError> {
        let session = after.session_id();
        if self.session_id != session.as_str() || self.events.len() > limit {
            return Err(ClientError::Protocol(
                "event page does not match its Session or limit",
            ));
        }
        let mut previous = after.sequence();
        let mut events = Vec::with_capacity(self.events.len());
        for event in self.events {
            let event = event.validate(session)?;
            if event.durability != Durability::Durable || event.sequence != previous.checked_add(1)
            {
                return Err(ClientError::Protocol(
                    "durable event page has a sequence gap",
                ));
            }
            previous = event
                .cursor
                .as_ref()
                .ok_or(ClientError::Protocol("durable event is missing its cursor"))?
                .sequence();
            events.push(event);
        }
        let last_cursor = events.last().and_then(|event| event.cursor.clone());
        let next_cursor = self.next_cursor.as_deref().map(parse_cursor).transpose()?;
        if (next_cursor.is_some() && next_cursor != last_cursor)
            || (self.has_more && next_cursor.is_none())
        {
            return Err(ClientError::Protocol(
                "next cursor would skip committed events or fail to advance",
            ));
        }
        Ok(EventPage {
            session_id: session.clone(),
            events,
            next_cursor: next_cursor.or(last_cursor),
            has_more: self.has_more,
        })
    }
}

pub(crate) fn parse_cursor(value: &str) -> Result<EventCursor, ClientError> {
    EventCursor::parse(value).map_err(|_| ClientError::Protocol("invalid event cursor"))
}

pub(crate) fn unexpired_unix_seconds(expiry: u64) -> bool {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .is_ok_and(|now| expiry > now.as_secs())
}
