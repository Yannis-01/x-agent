//! WebSocket 订阅持久事实和连接内实时信号，分别推进各自的序号。

use super::{
    EventReadError, EventReader, QuarantineHandler, QuarantineOutcome,
    controls::{Command, ControlSession, wait_for_read_revocation},
    transient,
};
use crate::browser_socket::{BrowserConnection, BrowserLease, PROTOCOL, invalid_ticket};
use crate::observability::event_connections::{self, Connection, EventBacklog, Transport};
use crate::service::LocalAccess;
use crate::service::{ShutdownSignal, wait_for_shutdown};
use crate::{EventQuery, EventView, ServerState};
use crate::{RequestIdentity, device_credentials::TokenScope};
use axum::{
    Extension,
    extract::{
        Path, Query, State,
        ws::{Message, WebSocket},
    },
    http::{Extensions, HeaderMap, HeaderValue},
    response::{IntoResponse, Response},
};
use core_runtime_services::edge::ManagedWebSocketUpgrade as WebSocketUpgrade;
use futures_util::{SinkExt, Stream, StreamExt, stream};
use std::{io, pin::pin, sync::Arc, time::Duration, vec::IntoIter};
use tokio::time::{Instant, sleep_until, timeout};

#[path = "subscriptions/attempts.rs"]
mod attempts;
#[path = "subscriptions/control.rs"]
mod control;
use attempts::AttemptBoundaries;

#[cfg(test)]
#[path = "../../tests/unit/events/subscriptions/tests.rs"]
mod tests;

type StreamStops = (
    Option<Extension<ShutdownSignal>>,
    Option<Extension<core_runtime_services::edge::EdgeCancellation>>,
    Option<Extension<core_runtime_services::edge::EdgeOperations>>,
);

const IDLE_POLL_INTERVAL: Duration = Duration::from_millis(500);
const SOCKET_WRITE_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_CLIENT_FRAME_SIZE: usize = 64 * 1024;

pub(crate) async fn stream_events_websocket(
    ws: WebSocketUpgrade,
    State(state): State<ServerState>,
    Path(session_id): Path<String>,
    Query(query): Query<EventQuery>,
    headers: HeaderMap,
    (stop, edge, operations): StreamStops,
    (access, backlog): (
        Option<Extension<LocalAccess>>,
        Option<Extension<EventBacklog>>,
    ),
) -> Response {
    let can_quarantine = access
        .as_ref()
        .is_none_or(|Extension(access)| !access.is_maintenance());
    match open_subscription(&state, &session_id, query, &headers, can_quarantine).await {
        Ok(subscription) => {
            let lease = access.as_ref().and_then(|access| access.gate.enter());
            if access.is_some() && lease.is_none() {
                return axum::http::StatusCode::SERVICE_UNAVAILABLE.into_response();
            }
            let controls = Arc::new(ControlSession {
                state,
                session_id,
                headers,
                access: access.map(|extension| extension.0),
            });
            ws.max_frame_size(MAX_CLIENT_FRAME_SIZE)
                .max_message_size(MAX_CLIENT_FRAME_SIZE)
                .on_upgrade(move |socket| async move {
                    let _lease = lease;
                    send_websocket_events(
                        socket,
                        subscription,
                        SocketAccess::Native(controls),
                        (stop.map(|extension| extension.0), edge, operations),
                        backlog.map(|extension| extension.0),
                    )
                    .await
                })
                .into_response()
        }
        Err(error) => error.response_for_headers().await,
    }
}

pub(crate) async fn stream_events_browser_websocket(
    ws: WebSocketUpgrade,
    State(state): State<ServerState>,
    Path(session_id): Path<String>,
    Query(query): Query<EventQuery>,
    (stop, edge, operations): StreamStops,
    (access, backlog, connection): (
        Option<Extension<LocalAccess>>,
        Option<Extension<EventBacklog>>,
        Option<Extension<BrowserConnection>>,
    ),
) -> Response {
    let Some(Extension(access)) = access else {
        return invalid_ticket();
    };
    let Some(Extension(connection)) = connection else {
        return invalid_ticket();
    };
    let BrowserConnection { lease, owner } = connection;
    let Some(host_lease) = access.gate.enter() else {
        return axum::http::StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    match open_owned_subscription(
        &state,
        &session_id,
        query,
        None,
        owner,
        !access.is_maintenance(),
    )
    .await
    {
        Ok(subscription) => ws
            .protocols([PROTOCOL])
            .max_frame_size(MAX_CLIENT_FRAME_SIZE)
            .max_message_size(MAX_CLIENT_FRAME_SIZE)
            .on_upgrade(move |socket| async move {
                let _lease = host_lease;
                send_websocket_events(
                    socket,
                    subscription,
                    SocketAccess::Browser(lease),
                    (stop.map(|Extension(stop)| stop), edge, operations),
                    backlog.map(|extension| extension.0),
                )
                .await
            })
            .into_response(),
        Err(error) if error.is_cursor_error() => {
            if lease.authorized_owner().await.is_none() {
                return invalid_ticket();
            }
            error.response_for_owner().await
        }
        Err(error) => error.into_response(),
    }
}

async fn open_subscription(
    state: &ServerState,
    session_id: &str,
    query: EventQuery,
    headers: &HeaderMap,
    can_quarantine: bool,
) -> Result<Subscription, EventReadError> {
    let owner = match state
        .identify(headers, TokenScope::Read)
        .ok_or(EventReadError::Unauthorized)?
    {
        RequestIdentity::Launcher => "local-user".to_owned(),
        RequestIdentity::Device { owner_id, .. } => owner_id,
    };
    open_owned_subscription(
        state,
        session_id,
        query,
        headers.get("last-event-id"),
        owner,
        can_quarantine,
    )
    .await
}

async fn open_owned_subscription(
    state: &ServerState,
    session_id: &str,
    query: EventQuery,
    last_event_id: Option<&HeaderValue>,
    owner: String,
    can_quarantine: bool,
) -> Result<Subscription, EventReadError> {
    let store = state
        .storage
        .clone()
        .ok_or(EventReadError::MissingStorage)?;
    let source = state.verified_event_reader(&store);
    let quarantine: QuarantineHandler = if can_quarantine {
        let store = store.clone();
        Arc::new(move |_, issue| match store.quarantine_session(issue) {
            Ok(Some(_)) => QuarantineOutcome::Isolated,
            Ok(None) => QuarantineOutcome::Stale,
            Err(_) => QuarantineOutcome::Unavailable,
        })
    } else {
        Arc::new(|_, _| QuarantineOutcome::NotAllowed)
    };
    let reader = EventReader::open(
        source,
        state.lifecycle_context().as_ref(),
        session_id,
        query,
        last_event_id,
        &Extensions::new(),
        quarantine,
    )
    .await?;
    let live = state.transients.subscribe(owner, session_id.to_owned());
    // V2 公开事件只走事件总线；会话订阅同时监听总线并按会话过滤。
    let public = state.sse_event_bus().map(|bus| bus.subscribe());
    // 首次读取在升级或发送 SSE 响应头之前执行，仍能返回普通 HTTP 错误。
    let pending = reader
        .read_after(reader.after_sequence, reader.limit, &Extensions::new())
        .await?;
    Ok(Subscription {
        durable_poll: pending
            .is_empty()
            .then(|| Instant::now() + IDLE_POLL_INTERVAL),
        reader,
        pending: pending.into_iter(),
        live: Some(live),
        public,
        attempts: AttemptBoundaries::default(),
        ended: false,
    })
}

struct Subscription {
    reader: EventReader,
    pending: IntoIter<EventView>,
    durable_poll: Option<Instant>,
    live: Option<transient::Receiver>,
    public: Option<tokio::sync::broadcast::Receiver<core_contracts::sse_event::ServerEvent>>,
    attempts: AttemptBoundaries,
    ended: bool,
}

enum StreamFrame {
    Durable(Box<EventView>),
    Transient(transient::Frame),
    Public(core_contracts::sse_event::ServerEvent),
}

impl StreamFrame {
    fn durable_sequence(&self) -> Option<i64> {
        match self {
            Self::Durable(event) => Some(event.sequence),
            Self::Transient(_) | Self::Public(_) => None,
        }
    }
}

impl Subscription {
    fn connect(&self, transport: Transport, backlog: Option<&EventBacklog>) -> Connection {
        event_connections::connect(
            transport,
            backlog,
            &self.reader.session_id,
            self.reader.after_sequence,
        )
    }

    fn events(self) -> impl Stream<Item = Result<StreamFrame, io::Error>> {
        stream::unfold(self, |mut subscription| async move {
            if subscription.ended {
                return None;
            }
            let result = subscription.next_event().await;
            subscription.ended = result.is_err();
            Some((result, subscription))
        })
    }

    async fn next_event(&mut self) -> Result<StreamFrame, io::Error> {
        loop {
            if let Some(event) = self.pending.next() {
                self.reader.after_sequence = event.sequence;
                self.attempts.observe(&event);
                return Ok(StreamFrame::Durable(Box::new(event)));
            }
            // 实时流不能重置查询时钟。即使一直收到 Token，也按时读取持久事实。
            if let Some(deadline) = self.durable_poll {
                let session = self.reader.session_id.clone();
                let live = &mut self.live;
                let public = &mut self.public;
                tokio::select! {
                    biased;
                    () = sleep_until(deadline) => {}
                    signal = async {
                        match live {
                            Some(receiver) => receiver.recv().await,
                            None => std::future::pending().await,
                        }
                    } => match signal {
                        Some(signal) if self.attempts.accepts(&signal) => {
                            return Ok(StreamFrame::Transient(signal));
                        }
                        Some(_) => continue,
                        None => {
                            *live = None;
                            continue;
                        }
                    },
                    event = async {
                        match public {
                            Some(receiver) => receiver.recv().await.ok(),
                            None => std::future::pending().await,
                        }
                    } => match event {
                        Some(event) if event.session_id.as_deref() == Some(session.as_str()) => {
                            return Ok(StreamFrame::Public(event));
                        }
                        Some(_) => continue,
                        None => {
                            *public = None;
                            continue;
                        }
                    },
                }
            }
            let events = self
                .reader
                .read_after(
                    self.reader.after_sequence,
                    self.reader.limit,
                    &Extensions::new(),
                )
                .await
                .map_err(|error| {
                    let message = match error {
                        EventReadError::RecoveryRequired => {
                            "durable events failed verification; Session requires recovery"
                        }
                        _ => "event storage read failed",
                    };
                    io::Error::other(message)
                })?;
            self.durable_poll = events
                .is_empty()
                .then(|| Instant::now() + IDLE_POLL_INTERVAL);
            self.pending = events.into_iter();
        }
    }
}

enum SocketAccess {
    Native(Arc<ControlSession>),
    Browser(BrowserLease),
}

impl SocketAccess {
    async fn wait_for_revocation(&self) {
        match self {
            Self::Native(controls) => {
                wait_for_read_revocation(
                    controls.access.clone(),
                    controls.headers.clone(),
                    controls.session_id.clone(),
                )
                .await
            }
            Self::Browser(lease) => lease.wait_for_revocation().await,
        }
    }
}

async fn send_websocket_events(
    mut socket: WebSocket,
    subscription: Subscription,
    access: SocketAccess,
    (stop, edge, operations): (
        Option<ShutdownSignal>,
        Option<Extension<core_runtime_services::edge::EdgeCancellation>>,
        Option<Extension<core_runtime_services::edge::EdgeOperations>>,
    ),
    backlog: Option<EventBacklog>,
) {
    // 升级完成后计入活动连接，重订只替换事件流，沿用当前 WebSocket 租约。
    let transport = match &access {
        SocketAccess::Native(_) => Transport::NativeWebSocket,
        SocketAccess::Browser(_) => Transport::BrowserWebSocket,
    };
    let connection = subscription.connect(transport, backlog.as_ref());
    let mut events = Box::pin(subscription.events());
    let mut last_stream_sequence = 0_i64;
    let mut stopped = pin!(wait_for_shutdown(stop));
    let mut revoked = pin!(access.wait_for_revocation());
    let mut retired = pin!(wait_for_edge_retirement(edge));
    loop {
        tokio::select! {
            () = &mut retired => return,
            () = &mut stopped => {
                let _ = timeout(SOCKET_WRITE_TIMEOUT, socket.send(Message::Close(None))).await;
                return;
            },
            () = &mut revoked => {
                let _ = timeout(SOCKET_WRITE_TIMEOUT, socket.send(Message::Close(None))).await;
                return;
            },
            incoming = socket.recv() => match incoming {
                Some(Ok(Message::Close(_))) => {
                    // 底层在读取 Close 后已排队应答，刷新后即可退出。
                    let _ = timeout(SOCKET_WRITE_TIMEOUT, socket.flush()).await;
                    return;
                }
                Some(Ok(Message::Text(command))) => {
                    let SocketAccess::Native(controls) = &access else {
                        // 浏览器流不接控制命令，写请求走带 CSRF 的 HTTP。
                        let _ = timeout(SOCKET_WRITE_TIMEOUT, socket.send(Message::Close(None))).await;
                        return;
                    };
                    let _operation = match &operations {
                        Some(Extension(activity)) => match activity.admit() { Some(permit) => Some(permit), None => return },
                        None => None,
                    };
                    let (reply, replacement) = match serde_json::from_str::<Command>(&command) {
                        Ok(Command::Subscribe(input)) => match control::subscribe(controls, input).await {
                            Ok((reply, subscription)) => (reply, Some(subscription)),
                            Err(reply) => (reply, None),
                        },
                        command => (controls.dispatch(command).await, None),
                    };
                    if !matches!(
                        timeout(SOCKET_WRITE_TIMEOUT, socket.send(Message::Text(reply.to_string().into()))).await,
                        Ok(Ok(()))
                    ) {
                        return;
                    }
                    if let Some(replacement) = replacement {
                        // 快照回执先出站，新订阅才开始回放。失败重订不丢弃当前读取位置。
                        connection.subscription_rebased(replacement.reader.after_sequence);
                        events = Box::pin(replacement.events());
                    }
                }
                None | Some(Err(_)) => return,
                _ => {}
            },
            event = events.next() => {
                let Some(Ok(event)) = event else { return; };
                let payload = match &event {
                    StreamFrame::Durable(view) => serde_json::to_string(view),
                    StreamFrame::Transient(frame) => {
                        let Some(sequence) = last_stream_sequence.checked_add(1) else { return; };
                        last_stream_sequence = sequence;
                        serde_json::to_string(&frame.wire_at(sequence))
                    }
                    StreamFrame::Public(event) => {
                        let Some(sequence) = last_stream_sequence.checked_add(1) else { return; };
                        last_stream_sequence = sequence;
                        serde_json::to_string(&serde_json::json!({
                            "id": event.id,
                            "sequence": sequence,
                            "type": event.event_type,
                            "session_id": event.session_id,
                            "payload": event.payload,
                            "created_at": event.created_at,
                        }))
                    }
                };
                let Ok(payload) = payload else { return; };
                if !matches!(
                    timeout(SOCKET_WRITE_TIMEOUT, socket.send(Message::Text(payload.into()))).await,
                    Ok(Ok(()))
                ) {
                    return;
                }
                if let Some(sequence) = event.durable_sequence() {
                    connection.durable_sent(sequence);
                }
            }
        }
    }
}

async fn wait_for_edge_retirement(
    edge: Option<Extension<core_runtime_services::edge::EdgeCancellation>>,
) {
    match edge {
        Some(Extension(generation)) => generation.cancelled().await,
        None => std::future::pending().await,
    }
}
