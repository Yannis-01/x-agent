//! 单元进程与它的通道。

use crate::protocol::{MAX_FRAME_BYTES, SidecarError, SidecarErrorKind};
use async_trait::async_trait;
use external_wire::boundary::{FrameError, FrameReader};
use std::sync::Arc;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::process::{Child, Command};
use tokio::sync::Mutex;
use tokio::time::timeout;

#[async_trait]
pub trait SidecarTransport: Send + Sync + 'static {
    /// 建立通道；对已关闭的传输再次调用即重新拉起。
    async fn connect(&self) -> Result<(), SidecarError>;
    /// 写一帧（不含换行）。
    async fn send(&self, frame: &str) -> Result<(), SidecarError>;
    /// 读下一帧。`None` 表示对端关闭了通道。
    async fn recv(&self) -> Result<Option<String>, SidecarError>;
    /// 关闭通道并回收进程。
    async fn shutdown(&self) -> Result<(), SidecarError>;
}

/// Windows 上单元连接的双工命名管道路径经这个环境变量传给单元。
pub const CHANNEL_PIPE_ENV: &str = "CODEAGENT_UNIT_CHANNEL";

/// 单元只继承这些环境变量，内核的凭据与配置不进入单元。
const INHERITED_ENV: [&str; 10] = [
    "PATH",
    "TEMP",
    "TMP",
    "SYSTEMROOT",
    "COMSPEC",
    "PATHEXT",
    "HOME",
    "USERPROFILE",
    "LANG",
    "LC_ALL",
];

type ChannelReader = FrameReader<Box<dyn AsyncRead + Send + Unpin>>;
type ChannelWriter = Box<dyn AsyncWrite + Send + Unpin>;

/// 由内核直接拉起的单元进程：`node <运行时入口>`，父进程为内核进程。
///
/// 单元与内核之间只有一条通道：Unix 上是 socketpair 的一端，拉起时放到单元的 fd 3；
/// Windows 上是内核建好的双工命名管道，路径经 [`CHANNEL_PIPE_ENV`] 传给单元。
pub struct UnitProcessTransport {
    node_path: Arc<str>,
    runtime_entry: Arc<str>,
    env: Vec<(String, String)>,
    child: Mutex<Option<Child>>,
    writer: Mutex<Option<ChannelWriter>>,
    reader: Mutex<Option<ChannelReader>>,
}

impl UnitProcessTransport {
    pub fn new(node_path: &str, runtime_entry: &str) -> Self {
        Self {
            node_path: Arc::from(node_path),
            runtime_entry: Arc::from(runtime_entry),
            env: Vec::new(),
            child: Mutex::new(None),
            writer: Mutex::new(None),
            reader: Mutex::new(None),
        }
    }

    /// 在白名单之外再给单元设一个环境变量。
    pub fn with_env(mut self, name: &str, value: &str) -> Self {
        self.env.push((name.to_owned(), value.to_owned()));
        self
    }

    fn command(&self) -> Command {
        let mut command = Command::new(self.node_path.as_ref());
        command
            .arg(self.runtime_entry.as_ref())
            .env_clear()
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true);
        for name in INHERITED_ENV {
            if let Some(value) = std::env::var_os(name) {
                command.env(name, value);
            }
        }
        for (name, value) in &self.env {
            // 会话私有的凭据即使被显式附加，也不交给插件进程。
            if !name
                .to_ascii_uppercase()
                .starts_with("CODEAGENT_SESSION_PROFILE_")
            {
                command.env(name, value);
            }
        }
        command
    }
}

#[async_trait]
impl SidecarTransport for UnitProcessTransport {
    async fn connect(&self) -> Result<(), SidecarError> {
        let (mut child, reader, writer) = launch(self.command()).await?;
        if let Some(mut stderr) = child.stderr.take() {
            tokio::spawn(async move {
                let mut buffer = vec![0_u8; 4096];
                loop {
                    match stderr.read(&mut buffer).await {
                        Ok(0) | Err(_) => break,
                        Ok(read) => {
                            let text = String::from_utf8_lossy(&buffer[..read]);
                            for line in text.lines() {
                                eprintln!("plugin host unit stderr: {line}");
                            }
                        }
                    }
                }
            });
        }
        *self.child.lock().await = Some(child);
        *self.writer.lock().await = Some(writer);
        *self.reader.lock().await = Some(FrameReader::with_limit(reader, MAX_FRAME_BYTES));
        Ok(())
    }

    async fn send(&self, frame: &str) -> Result<(), SidecarError> {
        if frame.len().saturating_add(1) > MAX_FRAME_BYTES {
            return Err(SidecarError::kind(SidecarErrorKind::InvalidRequest)
                .with_detail("frame exceeds maximum size"));
        }
        let mut guard = self.writer.lock().await;
        let Some(writer) = guard.as_mut() else {
            return Err(SidecarError::kind(SidecarErrorKind::TransportUnavailable));
        };
        let mut line = Vec::with_capacity(frame.len() + 1);
        line.extend_from_slice(frame.as_bytes());
        line.push(b'\n');
        writer.write_all(&line).await.map_err(transport_error)?;
        writer.flush().await.map_err(transport_error)
    }

    async fn recv(&self) -> Result<Option<String>, SidecarError> {
        let mut guard = self.reader.lock().await;
        let Some(reader) = guard.as_mut() else {
            return Ok(None);
        };
        match reader.next_frame().await {
            Ok(frame) => Ok(frame),
            Err(FrameError::PartialFrame) => {
                Err(SidecarError::kind(SidecarErrorKind::InvalidRequest)
                    .with_detail("partial frame before transport closed"))
            }
            Err(error) => Err(SidecarError::kind(SidecarErrorKind::TransportUnavailable)
                .with_detail(error.to_string())),
        }
    }

    async fn shutdown(&self) -> Result<(), SidecarError> {
        *self.writer.lock().await = None;
        let child = self.child.lock().await.take();
        if let Some(mut child) = child {
            let _ = child.kill().await;
            let _ = child.wait().await;
        }
        let _ = timeout(std::time::Duration::from_secs(1), async {
            *self.reader.lock().await = None;
        })
        .await;
        Ok(())
    }
}

fn transport_error(error: std::io::Error) -> SidecarError {
    SidecarError::kind(SidecarErrorKind::TransportUnavailable).with_detail(error.to_string())
}

fn launch_error(error: std::io::Error) -> SidecarError {
    SidecarError::kind(SidecarErrorKind::NodeUnavailable).with_detail(error.to_string())
}

#[cfg(unix)]
async fn launch(
    mut command: Command,
) -> Result<(Child, Box<dyn AsyncRead + Send + Unpin>, ChannelWriter), SidecarError> {
    use std::os::fd::{AsRawFd, OwnedFd};

    let (kernel_end, unit_end) = std::os::unix::net::UnixStream::pair().map_err(launch_error)?;
    kernel_end.set_nonblocking(true).map_err(launch_error)?;
    let unit_fd: OwnedFd = unit_end.into();
    let raw = unit_fd.as_raw_fd();
    // SAFETY: fork 之后、exec 之前只调用异步信号安全的 dup2 与 fcntl，把通道放到 fd 3；
    // dup2 得到的描述符不带 CLOEXEC，exec 之后仍然有效。
    unsafe {
        command.pre_exec(move || {
            // 通道恰好已经是 fd 3 时 dup2 什么也不做，要单独清掉 CLOEXEC。
            let result = if raw == 3 {
                libc::fcntl(3, libc::F_SETFD, 0)
            } else {
                libc::dup2(raw, 3)
            };
            if result == -1 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let child = command.spawn().map_err(launch_error)?;
    // 子进程已持有副本；父进程这一端关掉，单元退出时内核读到 EOF。
    drop(unit_fd);
    let stream = tokio::net::UnixStream::from_std(kernel_end).map_err(launch_error)?;
    let (reader, writer) = stream.into_split();
    Ok((child, Box::new(reader), Box::new(writer)))
}

#[cfg(windows)]
async fn launch(
    mut command: Command,
) -> Result<(Child, Box<dyn AsyncRead + Send + Unpin>, ChannelWriter), SidecarError> {
    use std::sync::atomic::{AtomicU64, Ordering};
    use tokio::net::windows::named_pipe::ServerOptions;

    static NEXT: AtomicU64 = AtomicU64::new(1);
    let name = format!(
        r"\\.\pipe\codeagent-unit-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    );
    let server = ServerOptions::new()
        .first_pipe_instance(true)
        .reject_remote_clients(true)
        .max_instances(1)
        .create(&name)
        .map_err(launch_error)?;
    command.env(CHANNEL_PIPE_ENV, &name);
    let mut child = command.spawn().map_err(launch_error)?;
    if let Err(error) = timeout(std::time::Duration::from_secs(30), server.connect())
        .await
        .map_err(|_| {
            SidecarError::kind(SidecarErrorKind::HandshakeTimeout)
                .with_detail("unit did not connect to its channel")
        })
        .and_then(|result| result.map_err(transport_error))
    {
        let _ = child.kill().await;
        return Err(error);
    }
    let (reader, writer) = tokio::io::split(server);
    Ok((child, Box::new(reader), Box::new(writer)))
}

#[cfg(not(any(unix, windows)))]
async fn launch(
    _: Command,
) -> Result<(Child, Box<dyn AsyncRead + Send + Unpin>, ChannelWriter), SidecarError> {
    Err(SidecarError::kind(SidecarErrorKind::NodeUnavailable)
        .with_detail("plugin host units are not supported on this platform"))
}

#[cfg(test)]
#[path = "../tests/unit/transport.rs"]
mod tests;
