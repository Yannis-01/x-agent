//! SSE 与 WebSocket 共享持久事实和连接内实时信号，分别推进各自的序号。

use super::{
    EventReadError, EventReader,
    controls::{Command, ControlSession, wait_for_read_revocation},
    transient,
};
use crate::browser_socket::{BrowserLease, PROTOCOL, invalid_ticket};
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
    http::{HeaderMap, HeaderValue, header},
    response::{
        IntoResponse, Response,
        sse::{Event as SseEvent, KeepAlive, Sse},
    },
};
use core_services::edge::ManagedWebSocketUpgrade as WebSocketUpgrade;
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
    Option<Extension<core_services::edge::EdgeCancellation>>,
    Option<Extension<core_services::edge::EdgeOperations>>,
);

const IDLE_POLL_INTERVAL: Duration = Duration::from_millis(500);
const SOCKET_WRITE_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_CLIENT_FRAME_SIZE: usize = 64 * 1024;

pub(crate) async fn stream_events_sse(
    State(state): State<ServerState>,
    Path(session_id): Path<String>,
    Query(query): Query<EventQuery>,
    headers: HeaderMap,
    (stop, edge, _operations): StreamStops,
    access: Option<Extension<LocalAccess>>,
    backlog: Option<Extension<EventBacklog>>,
) -> Response {
    let can_quarantine = access
        .as_ref()
        .is_none_or(|Extension(access)| !access.is_maintenance());
    match open_subscription(&state, &session_id, query, &headers, can_quarantine).await {
        Ok(subscription) => {
            let connection = subscription.connect(Transport::Sse, backlog.as_deref());
            (
                [(header::CACHE_CONTROL, "no-store")],
                Sse::new(
                    subscription
                        .events()
                        .map(move |frame| observed_sse_event(&connection, frame))
                        .take_until(wait_for_read_revocation(
                            access.map(|extension| extension.0),
                            headers,
                            session_id,
                        ))
                        .take_until(wait_for_shutdown(stop.map(|extension| extension.0)))
                        .take_until(wait_for_edge_retirement(edge)),
                )
                .keep_alive(KeepAlive::default()),
            )
                .into_response()
        }
        Err(error) => {
            error
                .response_for_headers(&state, &session_id, &headers, None)
                .await
        }
    }
}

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
            let controls = Arc::new(ControlSession {
                state,
                session_id,
                headers,
                access: access.map(|extension| extension.0),
            });
            ws.max_frame_size(MAX_CLIENT_FRAME_SIZE)
                .max_message_size(MAX_CLIENT_FRAME_SIZE)
                .on_upgrade(move |socket| {
                    send_websocket_events(
                        socket,
                        subscription,
                        SocketAccess::Native(controls),
                        (stop.map(|extension| extension.0), edge, operations),
                        backlog.map(|extension| extension.0),
                    )
                })
                .into_response()
        }
        Err(error) => {
            error
                .response_for_headers(&state, &session_id, &headers, None)
                .await
        }
    }
}

pub(crate) async fn stream_events_browser_websocket(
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
    let Some(Extension(access)) = access else {
        return invalid_ticket();
    };
    let Some((lease, owner)) = access
        .browser_tickets
        .redeem(&state, &session_id, &headers)
        .await
    else {
        return invalid_ticket();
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
            .on_upgrade(move |socket| {
                send_websocket_events(
                    socket,
                    subscription,
                    SocketAccess::Browser(lease),
                    (stop.map(|Extension(stop)| stop), edge, operations),
                    backlog.map(|extension| extension.0),
                )
            })
            .into_response(),
        Err(error) if error.is_cursor_error() => {
            let Some(owner) = lease.authorized_owner().await else {
                return invalid_ticket();
            };
            error
                .response_for_owner(&state, &session_id, Some(&owner), None)
                .await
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
    let reader = EventReader::open(state, session_id, query, last_event_id, can_quarantine).await?;
    let live = state.transients.subscribe(owner, session_id.to_owned());
    // 首次读取在升级或发送 SSE 响应头之前执行，仍能返回普通 HTTP 错误。
    let pending = reader
        .read_after(reader.after_sequence, reader.limit)
        .await?;
    Ok(Subscription {
        durable_poll: pending
            .is_empty()
            .then(|| Instant::now() + IDLE_POLL_INTERVAL),
        reader,
        pending: pending.into_iter(),
        live: Some(live),
        attempts: AttemptBoundaries::default(),
        ended: false,
    })
}

struct Subscription {
    reader: EventReader,
    pending: IntoIter<EventView>,
    durable_poll: Option<Instant>,
    live: Option<transient::Receiver>,
    attempts: AttemptBoundaries,
    ended: bool,
}

enum StreamFrame {
    Durable(Box<EventView>),
    Transient(transient::Frame),
}

impl StreamFrame {
    fn durable_sequence(&self) -> Option<i64> {
        match self {
            Self::Durable(event) => Some(event.sequence),
            Self::Transient(_) => None,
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
                if let Some(live) = &mut self.live {
                    tokio::select! {
                        biased;
                        () = sleep_until(deadline) => {}
                        signal = live.recv() => match signal {
                            Some(signal) if self.attempts.accepts(&signal) => {
                                return Ok(StreamFrame::Transient(signal));
                            }
                            Some(_) => continue,
                            None => { self.live = None; continue; }
                        }
                    }
                } else {
                    sleep_until(deadline).await;
                }
            }
            let events = self
                .reader
                .read_after(self.reader.after_sequence, self.reader.limit)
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

fn observed_sse_event(
    connection: &Connection,
    frame: Result<StreamFrame, io::Error>,
) -> Result<SseEvent, io::Error> {
    let sequence = frame.as_ref().ok().and_then(StreamFrame::durable_sequence);
    let event = sse_event(frame)?;
    // 此处只表示事件交给 SSE 响应体，无法知道浏览器何时收到或应用。
    if let Some(sequence) = sequence {
        connection.durable_sent(sequence);
    }
    Ok(event)
}

fn sse_event(frame: Result<StreamFrame, io::Error>) -> Result<SseEvent, io::Error> {
    let view = match frame? {
        StreamFrame::Transient(frame) => {
            // 不写 SSE id 行，浏览器保留上一个持久 Last-Event-ID。
            return SseEvent::default()
                .event(frame.event_type())
                .json_data(frame.wire())
                .map_err(io::Error::other);
        }
        StreamFrame::Durable(view) => view,
    };
    // Axum 对非法分隔符会 panic。异常记录让连接失败，不生成新的持久游标。
    if view.cursor.contains(['\n', '\r', '\0']) || view.event_type.contains(['\n', '\r']) {
        return Err(io::Error::other(
            "durable event contains invalid SSE fields",
        ));
    }
    SseEvent::default()
        .id(&view.cursor)
        .event(&view.event_type)
        .json_data(&view)
        .map_err(io::Error::other)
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
        Option<Extension<core_services::edge::EdgeCancellation>>,
        Option<Extension<core_services::edge::EdgeOperations>>,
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

async fn wait_for_edge_retirement(edge: Option<Extension<core_services::edge::EdgeCancellation>>) {
    match edge {
        Some(Extension(generation)) => generation.cancelled().await,
        None => std::future::pending().await,
    }
}
