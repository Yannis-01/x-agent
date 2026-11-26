//! 连接租约跟随底层传输，升级后的 WebSocket 仍受代次取消控制。
use agent_runtime_activity::{DetachedWritePermit, DetachedWrites};
use cordis_kernel::GenerationCancellation;
use futures_util::future::BoxFuture;
use std::{
    io,
    net::SocketAddr,
    pin::Pin,
    task::{Context, Poll},
};
use tokio::{
    io::{AsyncRead, AsyncWrite, ReadBuf},
    net::{TcpListener, TcpStream},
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
        let (stream, address) = axum::serve::Listener::accept(&mut self.listener).await;
        let generation = self.generation.clone();
        (
            RetiringIo {
                stream,
                cancelled: Box::pin(async move { generation.cancelled().await }),
                terminated: false,
                _lease: self.activity.admit(),
            },
            address,
        )
    }
    fn local_addr(&self) -> io::Result<SocketAddr> {
        self.listener.local_addr()
    }
}
pub(super) struct RetiringIo {
    stream: TcpStream,
    cancelled: BoxFuture<'static, ()>,
    terminated: bool,
    _lease: Option<DetachedWritePermit>,
}
impl RetiringIo {
    fn check(&mut self, cx: &mut Context<'_>) -> io::Result<()> {
        if self.terminated || self.cancelled.as_mut().poll(cx).is_ready() || self._lease.is_none() {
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
#[path = "../../tests/unit/plugin/transport.rs"]
mod tests;
