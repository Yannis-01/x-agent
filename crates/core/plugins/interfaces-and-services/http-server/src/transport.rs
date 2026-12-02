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
                _ = requests.cancelled() => StatusCode::SERVICE_UNAVAILABLE.into_response(),
                response = next.run(request) => {
                    let is_sse = response.headers().get(axum::http::header::CONTENT_TYPE)
                        .and_then(|value| value.to_str().ok())
                        .and_then(|value| value.parse::<mime::Mime>().ok())
                        .is_some_and(|mime| mime.essence_str() == "text/event-stream");
                    if is_sse {
                        response.map(|body| Body::from_stream(body.into_data_stream().take_until(streams.stop.cancelled_owned())))
                    } else {
                        response
                    }
                },
            }
        }
    }));
    let served = axum::serve(listener, router)
        .with_graceful_shutdown(async move {
            tokio::select! { _ = stop => {}, _ = generation.cancelled() => {} }
            stop_streams.cancel();
        })
        .await;
    upgrades.stop.cancel();
    upgrades.handlers.close_and_drain().await;
    served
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
        loop {
            let (stream, addr) = axum::serve::Listener::accept(&mut self.socket).await;
            let Ok(socket) = socket2::SockRef::from(&stream).try_clone() else {
                continue;
            };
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
        Pin::new(&mut self.stream).poll_write(cx, buf)
    }
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_flush(cx)
    }
    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_shutdown(cx)
    }
}
