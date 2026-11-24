//! 两种订阅传输共享同一个客户端游标与事件投影。

use crate::{
    ClientError, Event, SessionSnapshot, sse::SseSubscription, transport::Socket, wire::WireEvent,
};
use agent_contracts::EventCursor;

mod control;
mod websocket;
pub use control::SubscriptionSnapshot;
use websocket::WebSocketSubscription;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SubscriptionTransport {
    Sse,
    WebSocket,
}

pub struct ResumedSubscription {
    pub snapshot: SessionSnapshot,
    /// 为 true 时，客户端需先以快照重建投影；为 false 时，保留原有投影。
    pub reset_projection: bool,
    pub subscription: EventSubscription,
}

pub struct EventSubscription {
    transport: SubscriptionConnection,
    cursor: EventCursor,
    last_event_id: Option<String>,
    last_stream_sequence: Option<i64>,
}

pub(crate) enum SubscriptionConnection {
    Sse(SseSubscription),
    WebSocket(Box<WebSocketSubscription>),
}

impl SubscriptionConnection {
    pub(crate) fn websocket(socket: Socket) -> Self {
        Self::WebSocket(Box::new(WebSocketSubscription::new(socket)))
    }
}

impl EventSubscription {
    pub(crate) fn new(transport: SubscriptionConnection, cursor: EventCursor) -> Self {
        Self {
            transport,
            cursor,
            last_event_id: None,
            last_stream_sequence: None,
        }
    }

    /// 返回当前回放起点，或最近已交付给调用方的持久事件游标。
    pub fn cursor(&self) -> &EventCursor {
        &self.cursor
    }

    pub async fn next_event(&mut self) -> Result<Option<Event>, ClientError> {
        loop {
            let Some((event, sse_id)) = self.receive().await? else {
                return Ok(None);
            };
            if let Some(cursor) = &event.cursor {
                if sse_id.is_some_and(|id| id != cursor.to_string().as_bytes()) {
                    return Err(ClientError::Protocol(
                        "SSE id does not match the durable cursor",
                    ));
                }
                if !self.advance_durable(cursor, &event.event_id)? {
                    continue;
                }
            } else if let Some(sequence) = event.stream_sequence {
                if self
                    .last_stream_sequence
                    .is_some_and(|previous| sequence <= previous)
                {
                    continue;
                }
                self.last_stream_sequence = Some(sequence);
            }
            return Ok(Some(event));
        }
    }

    pub async fn close(mut self) -> Result<(), ClientError> {
        if let SubscriptionConnection::WebSocket(socket) = &mut self.transport {
            socket.close().await?;
        }
        Ok(())
    }

    fn advance_durable(
        &mut self,
        cursor: &EventCursor,
        event_id: &str,
    ) -> Result<bool, ClientError> {
        let current = self.cursor.sequence();
        let sequence = cursor.sequence();
        if sequence < current {
            return Ok(false);
        }
        if sequence == current {
            if self
                .last_event_id
                .as_deref()
                .is_some_and(|previous| previous != event_id)
            {
                return Err(ClientError::Protocol(
                    "two event IDs claim the same durable sequence",
                ));
            }
            return Ok(false);
        }
        if current.checked_add(1) != Some(sequence)
            || self.last_event_id.as_deref() == Some(event_id)
        {
            return Err(ClientError::Protocol(
                "durable event has a sequence gap or duplicate ID",
            ));
        }
        self.cursor = cursor.clone();
        self.last_event_id = Some(event_id.to_owned());
        Ok(true)
    }

    async fn receive(&mut self) -> Result<Option<(Event, Option<Vec<u8>>)>, ClientError> {
        let session = self.cursor.session_id();
        match &mut self.transport {
            SubscriptionConnection::Sse(subscription) => subscription
                .next_message()
                .await?
                .map(|message| {
                    let event: WireEvent =
                        serde_json::from_slice(&message.data).map_err(ClientError::Decode)?;
                    Ok((event.validate(session)?, message.id))
                })
                .transpose(),
            SubscriptionConnection::WebSocket(socket) => socket
                .receive_event(session)
                .await
                .map(|event| event.map(|event| (event, None))),
        }
    }
}
