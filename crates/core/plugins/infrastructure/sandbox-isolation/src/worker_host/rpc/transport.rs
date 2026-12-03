//! 接收一条本机连接，Worker 服务不开放 TCP 监听入口。

use super::{WorkerReadiness, WorkerRpc, readiness::StartupProbe};
use external_wire::worker::worker_server::WorkerServer;
use std::{
    future::Future,
    io,
    pin::Pin,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    task::{Context, Poll},
    time::Duration,
};
use tokio::{
    io::{AsyncRead, AsyncWrite, ReadBuf},
    sync::oneshot,
    time::{Instant, Sleep},
};
use tokio_stream::{StreamExt, once, pending};
use tonic::transport::{Error, Server, server::Connected};

const CONNECTION_DRAIN_TIMEOUT: Duration = Duration::from_millis(250);

pub use core_runtime_services::worker_host::LocalWorkerIo;

struct GuardedIo {
    stream: LocalWorkerIo,
    _lease: Option<crate::plugin::worker_host::ActiveSession>,
    handshake: Option<HandshakeDeadline>,
    close: Option<oneshot::Receiver<()>>,
    terminated: bool,
}

struct HandshakeDeadline {
    timer: Pin<Box<Sleep>>,
    authorized: Arc<AtomicBool>,
}

#[cfg(windows)]
pub async fn accept_named_pipe(pipe_id: &str) -> io::Result<LocalWorkerIo> {
    if pipe_id.is_empty()
        || pipe_id.len() > 100
        || !pipe_id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid worker pipe id",
        ));
    }
    let pipe = tokio::net::windows::named_pipe::ServerOptions::new()
        .reject_remote_clients(true)
        .first_pipe_instance(true)
        .max_instances(1)
        .create(format!(r"\\.\pipe\codeagent-{pipe_id}"))?;
    pipe.connect().await?;
    Ok(LocalWorkerIo::named_pipe(pipe))
}

impl GuardedIo {
    fn check_connection(&mut self, cx: &mut Context<'_>) -> io::Result<()> {
        if let Some(close) = &mut self.close
            && Pin::new(close).poll(cx).is_ready()
        {
            self.close = None;
            self.terminated = true;
        }
        if self.terminated {
            return Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "worker serving scope has ended",
            ));
        }
        if let Some(handshake) = &mut self.handshake {
            if handshake.authorized.load(Ordering::Acquire) {
                self.handshake = None;
            } else if handshake.timer.as_mut().poll(cx).is_ready() {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "worker handshake timed out",
                ));
            }
        }
        Ok(())
    }
}

impl AsyncRead for GuardedIo {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buffer: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let io = self.get_mut();
        io.check_connection(cx)?;
        Pin::new(&mut io.stream).poll_read(cx, buffer)
    }
}

impl AsyncWrite for GuardedIo {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buffer: &[u8],
    ) -> Poll<io::Result<usize>> {
        let io = self.get_mut();
        io.check_connection(cx)?;
        Pin::new(&mut io.stream).poll_write(cx, buffer)
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let io = self.get_mut();
        io.check_connection(cx)?;
        Pin::new(&mut io.stream).poll_flush(cx)
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let io = self.get_mut();
        io.check_connection(cx)?;
        Pin::new(&mut io.stream).poll_shutdown(cx)
    }
}

impl Connected for GuardedIo {
    type ConnectInfo = ();

    fn connect_info(&self) {}
}

struct ConnectionScope {
    rpc: WorkerRpc,
    close: Option<oneshot::Sender<()>>,
}

impl ConnectionScope {
    fn close(&mut self) {
        if let Some(close) = self.close.take() {
            let _ = close.send(());
        }
    }
}

impl Drop for ConnectionScope {
    fn drop(&mut self) {
        // 即使监督任务直接被撤回，也要交付未确认调用并关闭传输句柄。
        self.rpc.disconnected();
        self.close();
    }
}

pub(super) async fn serve(
    rpc: WorkerRpc,
    io: LocalWorkerIo,
    stop: impl Future<Output = ()> + Send,
    handshake_timeout: Duration,
    startup: Option<StartupProbe>,
    lease: Option<crate::plugin::worker_host::ActiveSession>,
) -> Result<(), Error> {
    let (close, receiver) = oneshot::channel();
    let (io, connection_closed) = io.observe_drop();
    let mut io = GuardedIo {
        stream: io,
        _lease: lease,
        handshake: None,
        close: Some(receiver),
        terminated: false,
    };
    let mut scope = ConnectionScope {
        rpc: rpc.clone(),
        close: Some(close),
    };
    let handshake_deadline = Instant::now() + handshake_timeout;
    if let Ok(mut state) = rpc.state() {
        state.handshake_deadline = Some(handshake_deadline);
    }
    // 在 I/O 层唤醒沉默连接，包括尚未发送 HTTP/2 preface 的 IPC 对端。
    io.handshake = Some(HandshakeDeadline {
        timer: Box::pin(tokio::time::sleep_until(handshake_deadline)),
        authorized: rpc.0.handshaken.clone(),
    });
    let (draining, drain_started) = oneshot::channel();
    let incoming = once(Ok::<_, io::Error>(io)).chain(pending());
    let on_stop = async {
        tokio::select! {
            _ = connection_closed => {
                if *rpc.0.readiness.borrow() == WorkerReadiness::Ready {
                    rpc.0.faults.record_unattributed_disconnect();
                }
            }
            _ = stop => {}
            _ = rpc.0.stopping.notified() => {}
            _ = rpc.wait_for_probe_failure(startup) => {}
        }
        rpc.disconnected();
        let _ = draining.send(());
    };
    let close_after_drain = async {
        if drain_started.await.is_ok() {
            // 允许写出停机和已收束调用的回执。预留窗口后终止仍占用连接的 HTTP/2 流，
            // 避免对端未结束的请求体让协议层无法完成退出。
            tokio::time::sleep(CONNECTION_DRAIN_TIMEOUT).await;
            scope.close();
        }
        std::future::pending::<()>().await;
    };
    let server = Server::builder()
        .add_service(WorkerServer::new(rpc.clone()))
        .serve_with_incoming_shutdown(incoming, on_stop);
    tokio::select! {
        result = server => result,
        () = rpc.supervise_deadlines() => unreachable!("deadline loop is always active"),
        () = close_after_drain => unreachable!("connection drain timer stays pending"),
    }
}
