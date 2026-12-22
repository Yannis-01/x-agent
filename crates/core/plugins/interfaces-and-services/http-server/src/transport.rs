//! Close accepted sockets, including upgraded connections, when the HTTP plugin retires.
use crate::upgrades::ServingUpgrades;
use agent_runtime_activity::DetachedWrites;
use axum::body::Body;
use axum::{
    Router,
    extract::Request,
    http::StatusCode,
    middleware::{self, Next},
    response::IntoResponse,
};
use cordis_plugin_sdk::GenerationCancellation;
use futures_util::StreamExt;
use futures_util::future::BoxFuture;
use std::{
    io,
    net::{Shutdown, SocketAddr},
    pin::Pin,
    task::{Context, Poll},
};
use tokio::{
    io::{AsyncRead, AsyncWrite, ReadBuf},
    net::{TcpListener, TcpStream},
    sync::oneshot,
};

pub(crate) async fn serve(
    socket: TcpListener,
    router: Router,
    stop: BoxFuture<'static, ()>,
    generation: GenerationCancellation,
    connections: DetachedWrites,
) -> io::Result<()> {
    let port = socket.local_addr().ok().map(|addr| addr.port());
    let listener = Listener {
        socket,
        generation: generation.clone(),
        connections,
    };
    let upgrades = ServingUpgrades::default();
    let stop_streams = upgrades.stop.clone();
    let _cancel_on_drop = stop_streams.clone().drop_guard();
    let streams = upgrades.clone();
    let requests = generation.clone();
    let router = router.layer(middleware::from_fn(move |mut request: Request, next: Next| {
        let requests = requests.clone();
        let streams = streams.clone();
        request.extensions_mut().insert(streams.clone());
        async move {
            tokio::select! {
                biased;
                _ = requests.cancelled() => agent_plugin_http::ApiError::from_status(StatusCode::SERVICE_UNAVAILABLE, "unavailable", "service is shutting down").into_response(),
                response = next.run(request) => {
                    if is_sse(&response) {
                        response.map(|body| Body::from_stream(body.into_data_stream().take_until(streams.stop.cancelled_owned())))
                    } else {
                        response
                    }
                },
            }
        }
    }));
    agent_telemetry::event!(Info, "HTTP listener started");
    tracing::info!(target: crate::LOG_TARGET, port, "HTTP listener started");
    let retiring = generation.clone();
    let served = axum::serve(
        listener,
        router.into_make_service_with_connect_info::<LocalPeer>(),
    )
    .with_graceful_shutdown(async move {
        tokio::select! { _ = stop => {}, _ = generation.cancelled() => {} }
        stop_streams.cancel();
    })
    .await;
    upgrades.stop.cancel();
    upgrades.handlers.close_and_drain().await;
    let reason = if served.is_err() {
        "serve_failed"
    } else if retiring.is_cancelled() {
        "plugin_retired"
    } else {
        "shutdown"
    };
    agent_telemetry::event!(Info, "HTTP listener stopped");
    tracing::info!(target: crate::LOG_TARGET, port, reason, "HTTP listener stopped");
    served
}

pub(crate) fn is_sse(response: &axum::response::Response) -> bool {
    response
        .headers()
        .get(axum::http::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<mime::Mime>().ok())
        .is_some_and(|mime| mime.essence_str() == "text/event-stream")
}

/// Derived from the accepted socket, never Host or proxy headers.
#[derive(Clone, Copy)]
pub(crate) struct LocalPeer(pub bool);

impl axum::extract::connect_info::Connected<axum::serve::IncomingStream<'_, Listener>>
    for LocalPeer
{
    fn connect_info(stream: axum::serve::IncomingStream<'_, Listener>) -> Self {
        Self(stream.remote_addr().ip().is_loopback())
    }
}

struct Listener {
    socket: TcpListener,
    generation: GenerationCancellation,
    connections: DetachedWrites,
}

impl axum::serve::Listener for Listener {
    type Io = Connection;
    type Addr = SocketAddr;

    async fn accept(&mut self) -> (Connection, SocketAddr) {
        let mut clone_failed = false;
        loop {
            let (stream, addr) = axum::serve::Listener::accept(&mut self.socket).await;
            let socket = match socket2::SockRef::from(&stream).try_clone() {
                Ok(socket) => socket,
                Err(error) => {
                    if !clone_failed {
                        agent_telemetry::event!(Warn, "HTTP socket duplication failed");
                        tracing::warn!(target: crate::LOG_TARGET, {"error.type" = ?error.kind()},
                            "HTTP socket duplication failed");
                        clone_failed = true;
                    }
                    continue;
                }
            };
            if clone_failed {
                agent_telemetry::event!(Info, "HTTP socket duplication recovered");
                tracing::info!(target: crate::LOG_TARGET, "HTTP socket duplication recovered");
            }
            let generation = self.generation.clone();
            let (dropped, closed) = oneshot::channel();
            let Some(permit) = self.connections.admit() else {
                continue;
            };
            tokio::spawn(async move {
                tokio::select! {
                    _ = generation.cancelled() => { let _ = socket.shutdown(Shutdown::Both); }
                    _ = closed => {}
                }
                drop(socket);
                drop(permit);
            });
            return (
                Connection {
                    stream,
                    _dropped: dropped,
                    stalled: WriteDeadline::default(),
                },
                addr,
            );
        }
    }
    fn local_addr(&self) -> io::Result<SocketAddr> {
        self.socket.local_addr()
    }
}

struct Connection {
    stream: TcpStream,
    _dropped: oneshot::Sender<()>,
    stalled: WriteDeadline,
}

impl AsyncRead for Connection {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_read(cx, buf)
    }
}

impl AsyncWrite for Connection {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let progress = Pin::new(&mut self.stream).poll_write(cx, buf);
        self.stalled.poll(cx, progress)
    }
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let progress = Pin::new(&mut self.stream).poll_flush(cx);
        self.stalled.poll(cx, progress)
    }
    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_shutdown(cx)
    }
}

/// Only arm the clock while the socket rejects a write. An idle stream has no deadline.
#[derive(Default)]
struct WriteDeadline(Option<Pin<Box<tokio::time::Sleep>>>);

impl WriteDeadline {
    fn poll<T>(
        &mut self,
        cx: &mut Context<'_>,
        progress: Poll<io::Result<T>>,
    ) -> Poll<io::Result<T>> {
        if progress.is_ready() {
            self.0 = None;
            return progress;
        }
        let timer = self.0.get_or_insert_with(|| {
            Box::pin(tokio::time::sleep(std::time::Duration::from_secs(30)))
        });
        if timer.as_mut().poll(cx).is_ready() {
            agent_telemetry::event!(Warn, "HTTP socket write stalled");
            tracing::warn!(target: crate::LOG_TARGET, {"error.type" = "write_timeout"},
                "HTTP socket write stalled");
            Poll::Ready(Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "socket write stalled",
            )))
        } else {
            Poll::Pending
        }
    }
}

#[cfg(test)]
#[path = "../tests/unit/transport.rs"]
mod deadline_tests;
