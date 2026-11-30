use super::*;
use cordis_plugin_sdk::{
    GenerationCancellation, InjectSpec, Plugin, PluginRunContext, PreparedPlugin, Runtime,
};
use std::{
    convert::Infallible,
    io,
    pin::Pin,
    sync::Mutex,
    task::{Context, Poll},
};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadBuf},
    sync::{Notify, oneshot},
    time::timeout,
};

struct CaptureCancellation;
impl Plugin for CaptureCancellation {
    type Config = Arc<Mutex<Option<oneshot::Sender<GenerationCancellation>>>>;
    type Input = Self::Config;
    type PrepareError = Infallible;
    type ApplyError = Infallible;
    fn name(&self) -> &str {
        "tests.capture-cancellation"
    }
    fn prepare(&self, input: Self::Config) -> Result<Self::Input, Infallible> {
        Ok(input)
    }
    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none()
    }
    async fn apply(&self, ctx: PluginRunContext, input: &Self::Input) -> Result<(), Infallible> {
        input
            .lock()
            .unwrap()
            .take()
            .unwrap()
            .send(ctx.cancellation())
            .unwrap();
        Ok(())
    }
}
struct PendingShutdown(Arc<Notify>);
impl AsyncRead for PendingShutdown {
    fn poll_read(
        self: Pin<&mut Self>,
        _: &mut Context<'_>,
        _: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Poll::Pending
    }
}
impl AsyncWrite for PendingShutdown {
    fn poll_write(
        self: Pin<&mut Self>,
        _: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Poll::Ready(Ok(buf.len()))
    }
    fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }
    fn poll_shutdown(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        self.0.notify_one();
        Poll::Pending
    }
}

#[tokio::test]
async fn retirement_wakes_pending_shutdown_and_repeated_io_remains_terminal() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let (send, receive) = oneshot::channel();
    let fiber = runtime
        .context()
        .spawn(
            PreparedPlugin::prepare(CaptureCancellation, Arc::new(Mutex::new(Some(send)))).unwrap(),
        )
        .await
        .unwrap();
    let generation = Arc::new(crate::worker_host::plugin::WorkerHostGeneration {
        cancellation: receive.await.unwrap(),
        active: Mutex::new(0),
        idle: Notify::new(),
    });
    let began = Arc::new(Notify::new());
    let mut io = GenerationIo::new(
        LocalWorkerIo::new(PendingShutdown(began.clone())),
        generation.clone(),
    )
    .unwrap();
    let stopping = tokio::spawn(async move {
        assert_eq!(
            io.shutdown().await.unwrap_err().kind(),
            io::ErrorKind::BrokenPipe
        );
        assert!(io.read_u8().await.is_err());
        assert!(io.write_u8(0).await.is_err());
        assert!(io.flush().await.is_err());
        assert!(io.shutdown().await.is_err());
    });
    timeout(Duration::from_secs(2), began.notified())
        .await
        .unwrap();
    fiber.dispose().await.unwrap();
    timeout(Duration::from_secs(2), stopping)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(generation.active_count(), 0);
}
