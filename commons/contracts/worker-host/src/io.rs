//! 本机已连接流的类型擦除与释放通知；连接建立和服务端守卫归 Host 实现。
use std::{
    io,
    pin::Pin,
    task::{Context, Poll},
};
use tokio::{
    io::{AsyncRead, AsyncWrite, ReadBuf},
    sync::oneshot,
};

pub trait LocalIo: AsyncRead + AsyncWrite + Unpin + Send + 'static {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send + 'static> LocalIo for T {}

pub struct LocalWorkerIo {
    stream: Box<dyn LocalIo>,
    disconnected: Option<oneshot::Sender<()>>,
}
impl LocalWorkerIo {
    /// 封装已建立的本机流；此容器不授予握手或执行权限。
    pub fn new(stream: impl LocalIo) -> Self {
        Self {
            stream: Box::new(stream),
            disconnected: None,
        }
    }
    pub fn in_process(stream: tokio::io::DuplexStream) -> Self {
        Self::new(stream)
    }
    #[cfg(unix)]
    pub fn unix_socket(stream: tokio::net::UnixStream) -> Self {
        Self::new(stream)
    }
    #[cfg(windows)]
    pub fn named_pipe(stream: tokio::net::windows::named_pipe::NamedPipeServer) -> Self {
        Self::new(stream)
    }
    pub fn observe_drop(mut self) -> (Self, oneshot::Receiver<()>) {
        let (send, receive) = oneshot::channel();
        self.disconnected = Some(send);
        (self, receive)
    }
}
impl Drop for LocalWorkerIo {
    fn drop(&mut self) {
        if let Some(sender) = self.disconnected.take() {
            let _ = sender.send(());
        }
    }
}
impl AsyncRead for LocalWorkerIo {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buffer: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(self.get_mut().stream.as_mut()).poll_read(cx, buffer)
    }
}
impl AsyncWrite for LocalWorkerIo {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buffer: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(self.get_mut().stream.as_mut()).poll_write(cx, buffer)
    }
    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(self.get_mut().stream.as_mut()).poll_flush(cx)
    }
    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(self.get_mut().stream.as_mut()).poll_shutdown(cx)
    }
}
