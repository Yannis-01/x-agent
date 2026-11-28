//! 连接租约跟随底层传输，升级后的 WebSocket 仍受代次取消控制。
use agent_runtime_activity::{DetachedWritePermit, DetachedWrites};
use cordis_plugin_sdk::GenerationCancellation;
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
pub(super) struct RetiringListener {
    pub listener: TcpListener,
    pub generation: GenerationCancellation,
    pub activity: DetachedWrites,
}
impl axum::serve::Listener for RetiringListener {
    type Io = RetiringIo;
    type Addr = SocketAddr;
    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        loop {
            let (stream, address) = axum::serve::Listener::accept(&mut self.listener).await;
            if let Ok(io) = RetiringIo::new(stream, self.generation.clone(), &self.activity) {
                return (io, address);
            }
        }
    }
    fn local_addr(&self) -> io::Result<SocketAddr> {
        self.listener.local_addr()
    }
}
pub(super) struct RetiringIo {
    stream: TcpStream,
    cancelled: BoxFuture<'static, ()>,
    terminated: bool,
    lease: Option<DetachedWritePermit>,
    _closed: Option<oneshot::Sender<()>>,
}
impl RetiringIo {
    fn new(
        stream: TcpStream,
        generation: GenerationCancellation,
        activity: &DetachedWrites,
    ) -> io::Result<Self> {
        let socket = stream.into_std()?;
        let shutdown = socket.try_clone()?;
        let stream = TcpStream::from_std(socket)?;
        let lease = activity
            .admit()
            .ok_or_else(|| io::Error::other("edge connection admission closed"))?;
        let shutdown_lease = activity
            .admit()
            .ok_or_else(|| io::Error::other("edge connection admission closed"))?;
        let (closed, dropped) = oneshot::channel::<()>();
        let retiring = generation.clone();
        tokio::spawn(async move {
            tokio::select! {
                biased;
                () = retiring.cancelled() => { let _ = shutdown.shutdown(Shutdown::Both); }
                _ = dropped => {}
            }
            // Track the duplicate too: release its permit only after the handle closes.
            drop(shutdown);
            drop(shutdown_lease);
        });
        Ok(Self {
            stream,
            cancelled: Box::pin(async move { generation.cancelled().await }),
            terminated: false,
            lease: Some(lease),
            _closed: Some(closed),
        })
    }

    fn check(&mut self, cx: &mut Context<'_>) -> io::Result<()> {
        if self.terminated || self.cancelled.as_mut().poll(cx).is_ready() || self.lease.is_none() {
            self.terminated = true;
            Err(io::Error::new(
                io::ErrorKind::ConnectionAborted,
                "edge generation closed",
            ))
        } else {
            Ok(())
        }
    }
}
impl AsyncRead for RetiringIo {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        this.check(cx)?;
        Pin::new(&mut this.stream).poll_read(cx, buf)
    }
}
impl AsyncWrite for RetiringIo {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let this = self.get_mut();
        this.check(cx)?;
        Pin::new(&mut this.stream).poll_write(cx, buf)
    }
    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        this.check(cx)?;
        Pin::new(&mut this.stream).poll_flush(cx)
    }
    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        this.check(cx)?;
        Pin::new(&mut this.stream).poll_shutdown(cx)
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/plugin/edge/transport.rs"]
mod tests;
