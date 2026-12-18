//! 单元进程与它的通道。

use crate::protocol::{MAX_FRAME_BYTES, SidecarError, SidecarErrorKind};
use async_trait::async_trait;
use external_wire::boundary::{FrameError, FrameReader, ReadFrame};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::process::{Child, Command};
use tokio::sync::{Mutex, OnceCell};
use tokio::task::JoinHandle;
use tokio::time::timeout;

#[async_trait]
pub trait SidecarTransport: Send + Sync + 'static {
    /// 建立通道；对已关闭的传输再次调用即重新拉起。
    async fn connect(
        &self,
    ) -> Result<(Box<dyn SidecarReader>, Box<dyn SidecarWriter>), SidecarError>;
    /// 回收进程，无需等待通道读写。
    async fn shutdown(&self) -> Result<(), SidecarError>;
}

#[async_trait]
pub trait SidecarWriter: Send {
    /// 写一帧（不含换行）。
    async fn send(&mut self, frame: &str) -> Result<(), SidecarError>;
}

#[async_trait]
pub trait SidecarReader: Send {
    /// 读下一帧。`None` 表示对端关闭了通道。
    async fn recv(&mut self) -> Result<Option<ReadFrame>, SidecarError>;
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

// AgentPluginHost 的 package.json 中 engines.node 声明的最低版本。
const MIN_NODE_VERSION: (u32, u32, u32) = (22, 18, 0);
const NODE_VERSION_TIMEOUT: Duration = Duration::from_secs(5);

type ChannelReader = FrameReader<Box<dyn AsyncRead + Send + Unpin>>;
type ChannelWriter = Box<dyn AsyncWrite + Send + Unpin>;

#[cfg(unix)]
const TERMINATE_GRACE: Duration = Duration::from_millis(250);

struct UnitProcess {
    child: Child,
    stderr_task: Option<JoinHandle<()>>,
    #[cfg(unix)]
    process_group: Option<libc::pid_t>,
}

impl UnitProcess {
    #[cfg(any(unix, windows))]
    fn new(mut child: Child) -> Self {
        let stderr_task = child.stderr.take().map(|stderr| {
            tokio::spawn(async move {
                let mut lines = BufReader::new(stderr).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    tracing::warn!(
                        target: "codeagent_extension_sidecar",
                        line = %line,
                        "sidecar unit stderr"
                    );
                }
            })
        });
        Self {
            #[cfg(unix)]
            process_group: child.id().map(|pid| pid as libc::pid_t),
            child,
            stderr_task,
        }
    }

    async fn shutdown(mut self) -> Result<(), SidecarError> {
        let result = self.terminate().await;
        if let Some(task) = &mut self.stderr_task {
            task.abort();
            let _ = task.await;
        }
        result.map_err(transport_error)
    }

    #[cfg(unix)]
    async fn terminate(&mut self) -> std::io::Result<()> {
        if let Some(group) = self.process_group {
            let signalled = signal_group(group, libc::SIGTERM)?;
            if signalled {
                let graceful = timeout(TERMINATE_GRACE, async {
                    loop {
                        if self.child.try_wait()?.is_some() && !signal_group(group, 0)? {
                            return Ok::<_, std::io::Error>(());
                        }
                        tokio::time::sleep(Duration::from_millis(10)).await;
                    }
                })
                .await;
                match graceful {
                    Ok(result) => result?,
                    Err(_) => {
                        signal_group(group, libc::SIGKILL)?;
                    }
                }
            }
            self.process_group = None;
        }
        self.child.wait().await.map(|_| ())
    }

    #[cfg(not(unix))]
    async fn terminate(&mut self) -> std::io::Result<()> {
        self.child.kill().await
    }
}

impl Drop for UnitProcess {
    fn drop(&mut self) {
        if let Some(task) = &self.stderr_task {
            task.abort();
        }
        #[cfg(unix)]
        if let Some(group) = self.process_group {
            let _ = signal_group(group, libc::SIGKILL);
        }
    }
}

#[cfg(unix)]
fn signal_group(group: libc::pid_t, signal: libc::c_int) -> std::io::Result<bool> {
    debug_assert!(group > 0);
    // SAFETY: group 是已启动单元的进程组 ID。负值只向该进程组发送信号。
    if unsafe { libc::kill(-group, signal) } == 0 {
        return Ok(true);
    }
    let error = std::io::Error::last_os_error();
    if error.raw_os_error() == Some(libc::ESRCH) {
        return Ok(false);
    }
    Err(error)
}

/// 由内核直接拉起的单元进程：`node <运行时入口>`，父进程为内核进程。
///
/// 单元与内核之间只有一条通道：Unix 上是 socketpair 的一端，拉起时放到单元的 fd 3；
/// Windows 上是内核建好的双工命名管道，路径经 [`CHANNEL_PIPE_ENV`] 传给单元。
pub struct UnitProcessTransport {
    node_path: Arc<str>,
    runtime_entry: Arc<str>,
    env: Vec<(String, String)>,
    process: Mutex<Option<UnitProcess>>,
    node_version_check: OnceCell<Result<(), SidecarError>>,
}

impl UnitProcessTransport {
    pub fn new(node_path: &str, runtime_entry: &str) -> Self {
        Self {
            node_path: Arc::from(node_path),
            runtime_entry: Arc::from(runtime_entry),
            env: Vec::new(),
            process: Mutex::new(None),
            node_version_check: OnceCell::new(),
        }
    }

    /// 在白名单之外再给单元设一个环境变量。
    pub fn with_env(mut self, name: &str, value: &str) -> Self {
        self.env.push((name.to_owned(), value.to_owned()));
        self
    }

    fn node_command(&self) -> Command {
        let mut command = Command::new(self.node_path.as_ref());
        command.env_clear().stdin(Stdio::null()).kill_on_drop(true);
        for name in INHERITED_ENV {
            if let Some(value) = std::env::var_os(name) {
                command.env(name, value);
            }
        }
        // 给 unit 一个可写 HOME；显式 with_env 仍然优先。
        let home = std::env::var_os("CODEAGENT_SIDECAR_HOME")
            .filter(|value| !value.is_empty())
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| std::env::temp_dir().join("codeagent-sidecar-home"));
        let _ = std::fs::create_dir_all(&home);
        command.env("HOME", &home).env("USERPROFILE", &home);
        command
    }

    fn command(&self) -> Command {
        let mut command = self.node_command();
        command
            .arg(self.runtime_entry.as_ref())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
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

    async fn check_node_version(&self) -> Result<Result<(), SidecarError>, SidecarError> {
        let child = self
            .node_command()
            .arg("--version")
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(launch_error)?;
        let output = timeout(NODE_VERSION_TIMEOUT, child.wait_with_output()).await;
        let version = match &output {
            Ok(Ok(output)) if output.status.success() => std::str::from_utf8(&output.stdout)
                .ok()
                .and_then(parse_node_version),
            _ => None,
        };
        if version.is_some_and(|version| version >= MIN_NODE_VERSION) {
            return Ok(Ok(()));
        }
        let detected = match version {
            Some((major, minor, patch)) => format!("{major}.{minor}.{patch}"),
            None if output.is_err() => "timeout".to_owned(),
            None => "unknown".to_owned(),
        };
        let (major, minor, patch) = MIN_NODE_VERSION;
        let minimum = format!("{major}.{minor}.{patch}");
        tracing::warn!(
            detected_version = %detected,
            minimum_version = %minimum,
            "Node version requirement is not met"
        );
        let error = SidecarError::kind(SidecarErrorKind::TransportUnavailable).with_detail(
            format!("Node version must be at least {minimum} (detected {detected})"),
        );
        if version.is_some() {
            Ok(Err(error))
        } else {
            Err(error)
        }
    }
}

fn parse_node_version(output: &str) -> Option<(u32, u32, u32)> {
    let version = output.trim();
    let mut parts = version.strip_prefix('v').unwrap_or(version).split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next()?.parse().ok()?;
    let patch = parts.next()?.parse().ok()?;
    parts.next().is_none().then_some((major, minor, patch))
}

#[async_trait]
impl SidecarTransport for UnitProcessTransport {
    async fn connect(
        &self,
    ) -> Result<(Box<dyn SidecarReader>, Box<dyn SidecarWriter>), SidecarError> {
        let mut process = self.process.lock().await;
        self.node_version_check
            .get_or_try_init(|| self.check_node_version())
            .await?
            .clone()?;
        if let Some(previous) = process.take() {
            previous.shutdown().await?;
        }
        let (unit, reader, writer) = launch(self.command()).await?;
        *process = Some(unit);
        Ok((
            Box::new(FrameReader::with_limit(reader, MAX_FRAME_BYTES)),
            Box::new(writer),
        ))
    }

    async fn shutdown(&self) -> Result<(), SidecarError> {
        let mut process = self.process.lock().await;
        if let Some(unit) = process.take() {
            unit.shutdown().await?;
        }
        Ok(())
    }
}

#[async_trait]
impl SidecarWriter for ChannelWriter {
    async fn send(&mut self, frame: &str) -> Result<(), SidecarError> {
        if frame.len().saturating_add(1) > MAX_FRAME_BYTES {
            return Err(SidecarError::kind(SidecarErrorKind::InvalidRequest)
                .with_detail("frame exceeds maximum size"));
        }
        let mut line = Vec::with_capacity(frame.len() + 1);
        line.extend_from_slice(frame.as_bytes());
        line.push(b'\n');
        self.write_all(&line).await.map_err(transport_error)?;
        self.flush().await.map_err(transport_error)
    }
}

#[async_trait]
impl SidecarReader for ChannelReader {
    async fn recv(&mut self) -> Result<Option<ReadFrame>, SidecarError> {
        match self.next_frame().await {
            Ok(frame) => Ok(frame),
            Err(FrameError::PartialFrame) => {
                Err(SidecarError::kind(SidecarErrorKind::InvalidRequest)
                    .with_detail("partial frame before transport closed"))
            }
            Err(error) => Err(SidecarError::kind(SidecarErrorKind::TransportUnavailable)
                .with_detail(error.to_string())),
        }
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
) -> Result<
    (
        UnitProcess,
        Box<dyn AsyncRead + Send + Unpin>,
        ChannelWriter,
    ),
    SidecarError,
> {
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
    let stream = tokio::net::UnixStream::from_std(kernel_end).map_err(launch_error)?;
    let child = command.process_group(0).spawn().map_err(launch_error)?;
    // 子进程已持有副本；父进程这一端关掉，单元退出时内核读到 EOF。
    drop(unit_fd);
    let (reader, writer) = stream.into_split();
    Ok((UnitProcess::new(child), Box::new(reader), Box::new(writer)))
}

#[cfg(windows)]
async fn launch(
    mut command: Command,
) -> Result<
    (
        UnitProcess,
        Box<dyn AsyncRead + Send + Unpin>,
        ChannelWriter,
    ),
    SidecarError,
> {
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
    let unit = UnitProcess::new(command.spawn().map_err(launch_error)?);
    if let Err(error) = timeout(Duration::from_secs(30), server.connect())
        .await
        .map_err(|_| {
            SidecarError::kind(SidecarErrorKind::HandshakeTimeout)
                .with_detail("unit did not connect to its channel")
        })
        .and_then(|result| result.map_err(transport_error))
    {
        let _ = unit.shutdown().await;
        return Err(error);
    }
    let (reader, writer) = tokio::io::split(server);
    Ok((unit, Box::new(reader), Box::new(writer)))
}

#[cfg(not(any(unix, windows)))]
async fn launch(
    _: Command,
) -> Result<
    (
        UnitProcess,
        Box<dyn AsyncRead + Send + Unpin>,
        ChannelWriter,
    ),
    SidecarError,
> {
    Err(SidecarError::kind(SidecarErrorKind::NodeUnavailable)
        .with_detail("plugin host units are not supported on this platform"))
}

#[cfg(test)]
#[path = "../tests/unit/transport.rs"]
mod tests;
