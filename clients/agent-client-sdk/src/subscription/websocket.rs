//! WebSocket 控制回执与领域事件共享同一底层连接。

use crate::{
    ClientError, Event, ProblemDetails,
    transport::{MAX_EVENT_BYTES, REQUEST_TIMEOUT, Socket},
    wire::WireEvent,
};
use agent_contracts::SessionId;
use futures_util::{SinkExt, StreamExt};
use serde::Deserialize;
use serde_json::Value;
use std::{collections::VecDeque, time::Duration};
use tokio::time::timeout;
use tokio_tungstenite::tungstenite::Message;

const MAX_PENDING_EVENTS: usize = 256;
const MAX_PENDING_BYTES: usize = 4 * MAX_EVENT_BYTES;

#[derive(Deserialize)]
#[serde(untagged)]
enum Frame {
    Control(ControlReply),
    Event(WireEvent),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ControlReply {
    #[serde(rename = "type")]
    kind: String,
    request_id: Option<String>,
    payload: Value,
}

pub(crate) struct WebSocketSubscription {
    socket: Option<Socket>,
    buffered: VecDeque<(Event, usize)>,
    buffered_bytes: usize,
}

impl WebSocketSubscription {
    pub(crate) fn new(socket: Socket) -> Self {
        Self {
            socket: Some(socket),
            buffered: VecDeque::new(),
            buffered_bytes: 0,
        }
    }

    pub(super) async fn control<T>(
        &mut self,
        session: &SessionId,
        request_id: &str,
        expected_kind: &str,
        command: Value,
        validate: impl FnOnce(Value) -> Result<T, ClientError>,
    ) -> Result<T, ClientError> {
        // 控制调用暂时持有连接。取消会直接关闭它，原游标及已缓冲事件仍由订阅持有。
        let mut socket = self
            .socket
            .take()
            .ok_or(ClientError::Protocol("WebSocket subscription is closed"))?;
        let result = timeout(
            REQUEST_TIMEOUT,
            self.exchange(
                &mut socket,
                session,
                request_id,
                expected_kind,
                command,
                validate,
            ),
        )
        .await
        .map_err(|_| ClientError::Timeout)
        .and_then(|result| result);
        if matches!(&result, Ok(_) | Err(ClientError::Api(_))) {
            self.socket = Some(socket);
        }
        result
    }

    async fn exchange<T>(
        &mut self,
        socket: &mut Socket,
        session: &SessionId,
        request_id: &str,
        expected_kind: &str,
        command: Value,
        validate: impl FnOnce(Value) -> Result<T, ClientError>,
    ) -> Result<T, ClientError> {
        socket
            .send(Message::Text(command.to_string().into()))
            .await
            .map_err(websocket_error)?;
        while let Some((frame, bytes)) = read_frame(socket).await? {
            match frame {
                Frame::Event(event) => self.buffer(event.validate(session)?, bytes)?,
                Frame::Control(reply) => {
                    return reply.validate(request_id, expected_kind, validate);
                }
            }
        }
        Err(ClientError::Protocol(
            "WebSocket closed before the control reply",
        ))
    }

    pub(super) async fn receive_event(
        &mut self,
        session: &SessionId,
    ) -> Result<Option<Event>, ClientError> {
        if let Some((event, bytes)) = self.buffered.pop_front() {
            self.buffered_bytes -= bytes;
            return Ok(Some(event));
        }
        let Some(socket) = &mut self.socket else {
            return Ok(None);
        };
        match read_frame(socket).await? {
            Some((Frame::Event(event), _)) => event.validate(session).map(Some),
            Some((Frame::Control(_), _)) => {
                self.socket = None;
                Err(ClientError::Protocol("unexpected WebSocket control reply"))
            }
            None => {
                self.socket = None;
                Ok(None)
            }
        }
    }

    pub(super) fn clear_buffer(&mut self) {
        self.buffered.clear();
        self.buffered_bytes = 0;
    }

    pub(super) async fn close(&mut self) -> Result<(), ClientError> {
        if let Some(socket) = &mut self.socket {
            timeout(Duration::from_secs(2), socket.close(None))
                .await
                .map_err(|_| ClientError::Timeout)?
                .map_err(websocket_error)?;
        }
        Ok(())
    }

    fn buffer(&mut self, event: Event, bytes: usize) -> Result<(), ClientError> {
        if self.buffered.len() >= MAX_PENDING_EVENTS
            || bytes > MAX_PENDING_BYTES - self.buffered_bytes
        {
            return Err(ClientError::ResponseTooLarge);
        }
        self.buffered_bytes += bytes;
        self.buffered.push_back((event, bytes));
        Ok(())
    }
}

async fn read_frame(socket: &mut Socket) -> Result<Option<(Frame, usize)>, ClientError> {
    while let Some(message) = socket.next().await {
        match message.map_err(websocket_error)? {
            Message::Text(text) => {
                let frame = serde_json::from_str(&text).map_err(ClientError::Decode)?;
                return Ok(Some((frame, text.len())));
            }
            Message::Close(_) => return Ok(None),
            Message::Ping(_) => socket.flush().await.map_err(websocket_error)?,
            Message::Binary(_) => {
                return Err(ClientError::Protocol("expected a JSON WebSocket message"));
            }
            _ => {}
        }
    }
    Ok(None)
}

impl ControlReply {
    fn validate<T>(
        self,
        request_id: &str,
        expected_kind: &str,
        validate: impl FnOnce(Value) -> Result<T, ClientError>,
    ) -> Result<T, ClientError> {
        if self.request_id.as_deref() != Some(request_id) {
            return Err(ClientError::Protocol(
                "WebSocket control request ID mismatch",
            ));
        }
        if self.kind == "error" {
            let problem: ProblemDetails =
                serde_json::from_value(self.payload).map_err(ClientError::Decode)?;
            if !(400..=599).contains(&problem.status)
                || problem
                    .request_id
                    .as_deref()
                    .is_some_and(|id| id != request_id)
            {
                return Err(ClientError::Protocol("invalid WebSocket problem response"));
            }
            return Err(ClientError::Api(Box::new(problem)));
        }
        if self.kind != expected_kind {
            return Err(ClientError::Protocol(
                "unexpected WebSocket control response type",
            ));
        }
        validate(self.payload)
    }
}

fn websocket_error(error: tokio_tungstenite::tungstenite::Error) -> ClientError {
    ClientError::WebSocket(Box::new(error))
}
