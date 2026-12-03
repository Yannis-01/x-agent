//! Unix Worker 工件暂存、本机 IPC 和进程生命周期。

#[cfg(target_os = "linux")]
#[path = "unix_worker/linux.rs"]
mod sandbox;
#[cfg(target_os = "macos")]
#[path = "unix_worker/macos.rs"]
mod sandbox;

use crate::executor::{worker_resources::NativeProcess, worker_termination::TerminationReport};
use core_runtime_services::worker_host::rpc::{LocalWorkerIo, WorkerRpcConfig};
use std::{
    fs::{self, OpenOptions},
    io::{self, Write},
    os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    process::Stdio,
    sync::Arc,
    time::Duration,
};
use tempfile::TempDir;
use tokio::{
    net::UnixListener,
    process::{Child, Command},
    sync::oneshot,
};

pub(super) struct PreparedWorker {
    listener: UnixListener,
    lifetime: WorkerLifetime,
    enable_invocation: bool,
}

pub(super) struct GuestRpcListener {
    listener: UnixListener,
    process_id: u32,
}

impl GuestRpcListener {
    pub(super) async fn connect(self, duration: Duration) -> io::Result<LocalWorkerIo> {
        let (stream, _) = tokio::time::timeout(duration, self.listener.accept())
            .await
            .map_err(|_| {
                io::Error::new(
                    io::ErrorKind::TimedOut,
                    "Worker invocation socket timed out",
                )
            })??;
        verify_peer(&stream, self.process_id)?;
        Ok(LocalWorkerIo::unix_socket(stream))
    }
}

pub(super) struct WorkerLifetime {
    #[cfg(target_os = "macos")]
    _liveness: std::os::unix::net::UnixStream,
    child: Child,
    _staging: TempDir,
    source: Option<Arc<NativeProcess>>,
    artifact_bytes: Option<u64>,
}

impl WorkerLifetime {
    pub(super) fn resource_source(&self) -> Option<Arc<NativeProcess>> {
        self.source.clone()
    }

    pub(super) fn artifact_bytes(&self) -> Option<u64> {
        self.artifact_bytes
    }

    pub(super) async fn wait(&mut self) -> io::Result<()> {
        self.child.wait().await.map(|_| ())
    }

    pub(super) async fn terminate_and_wait(&mut self) -> io::Result<()> {
        if self.child.try_wait()?.is_some() {
            return Ok(());
        }
        #[cfg(target_os = "linux")]
        self.child.start_kill()?;
        #[cfg(target_os = "macos")]
        self._liveness.shutdown(std::net::Shutdown::Both)?;
        // 保持实例锁和工件目录直到进程或监护进程完成回收，超时报告停机失败。
        tokio::time::timeout(Duration::from_secs(2), self.wait())
            .await
            .map_err(|_| {
                io::Error::new(
                    io::ErrorKind::TimedOut,
                    "Worker process did not exit after shutdown",
                )
            })?
    }
}

impl PreparedWorker {
    pub(super) fn start<Permit>(
        root: &Path,
        artifact: &[u8],
        identity: &WorkerRpcConfig,
        memory_limit: u64,
        enable_invocation: bool,
        acquire_creation_permit: impl FnOnce() -> io::Result<Permit>,
    ) -> io::Result<Self> {
        let root = private_root(root)?;
        let staging = tempfile::Builder::new().prefix("cw-").tempdir_in(root)?;
        fs::set_permissions(staging.path(), fs::Permissions::from_mode(0o700))?;
        let (executable, artifact_bytes) = write_worker(staging.path(), artifact)?;
        let socket = staging.path().join("host.sock");
        let listener = UnixListener::bind(&socket)?;
        fs::set_permissions(&socket, fs::Permissions::from_mode(0o600))?;
        let mut launch = sandbox::prepare(staging.path(), &executable, &socket, memory_limit)?;
        let guest_socket = launch.guest_socket.clone();
        configure(&mut launch.command, &guest_socket, identity);
        if enable_invocation {
            // 同一个已授权 socket 上，第二个连接只承载宿主调用。
            launch
                .command
                .env("CODEAGENT_WORKER_INVOKE_SOCKET", &guest_socket);
        }
        // 权限核对和进程创建相邻，暂存与沙箱配置不占用授权锁。
        let permit = acquire_creation_permit()?;
        let child = launch.command.spawn()?;
        drop(permit);
        Ok(Self {
            listener,
            enable_invocation,
            lifetime: WorkerLifetime {
                #[cfg(target_os = "macos")]
                _liveness: launch.liveness,
                child,
                _staging: staging,
                source: None,
                artifact_bytes,
            },
        })
    }

    pub(super) async fn accept(
        self,
        stop: &mut oneshot::Receiver<()>,
        timeout: Duration,
        report: Option<&mut TerminationReport>,
    ) -> io::Result<Option<(LocalWorkerIo, WorkerLifetime, Option<GuestRpcListener>)>> {
        let Self {
            listener,
            mut lifetime,
            enable_invocation,
        } = self;
        let connected = async {
            let process_id = lifetime.child.id().ok_or_else(exited)?;
            let stream = tokio::select! {
                biased;
                _ = &mut *stop => return Ok(None),
                exit = lifetime.wait() => {
                    exit?;
                    return Err(exited());
                }
                accepted = tokio::time::timeout(timeout, listener.accept()) => {
                    accepted.map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "Worker connection timed out"))??.0
                }
            };
            let peer_pid = verify_peer(&stream, process_id)?;
            Ok(Some((stream, process_id, peer_pid)))
        }.await;
        let (stream, process_id, peer_pid) = match connected {
            Ok(Some(result)) => result,
            outcome => {
                let cleanup = lifetime.terminate_and_wait().await;
                if let Some(report) = report {
                    report.record_release(&cleanup);
                }
                cleanup?;
                return outcome.map(|_| None);
            }
        };
        #[cfg(target_os = "linux")]
        let source = NativeProcess::capture(peer_pid, || {
            sandbox::belongs_to_launch(Some(peer_pid), process_id)
        });
        #[cfg(target_os = "macos")]
        let source = NativeProcess::capture(peer_pid, process_id);
        lifetime.source = source.map(Arc::new);
        let outbound = enable_invocation.then_some(GuestRpcListener {
            listener,
            process_id,
        });
        Ok(Some((
            LocalWorkerIo::unix_socket(stream),
            lifetime,
            outbound,
        )))
    }
}

fn verify_peer(stream: &tokio::net::UnixStream, process_id: u32) -> io::Result<i32> {
    let peer = stream.peer_cred()?;
    peer.pid()
        .filter(|pid| {
            peer.uid() == current_user() && sandbox::belongs_to_launch(Some(*pid), process_id)
        })
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::PermissionDenied,
                "Worker peer identity mismatch",
            )
        })
}

pub(super) fn new_nonce() -> io::Result<Vec<u8>> {
    let mut bytes = vec![0; 32];
    getrandom::fill(&mut bytes).map_err(|_| io::Error::other("Worker nonce generation failed"))?;
    Ok(bytes)
}

fn configure(command: &mut Command, socket: &Path, identity: &WorkerRpcConfig) {
    // 进程只继承运行这一条本机连接所需的标识和一次性 nonce。
    command
        .env_clear()
        .env("CODEAGENT_WORKER_SOCKET", socket)
        .env(
            "CODEAGENT_WORKER_NONCE",
            hex::encode(&identity.launch_nonce),
        )
        .env("CODEAGENT_WORKER_PLUGIN_ID", &identity.plugin_id)
        .env("CODEAGENT_WORKER_PLUGIN_VERSION", &identity.plugin_version)
        .env("CODEAGENT_WORKER_HOST_API_RANGE", &identity.host_api_range)
        .env(
            "CODEAGENT_WORKER_PROTOCOL_VERSION",
            &identity.protocol_version,
        )
        .env(
            "CODEAGENT_WORKER_CAPABILITY_DIGEST",
            &identity.capability_digest,
        )
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        // macOS 先关闭监护流。直接杀掉监护进程会绕过其对子进程的回收。
        .kill_on_drop(cfg!(target_os = "linux"));
}

fn exited() -> io::Error {
    io::Error::new(
        io::ErrorKind::UnexpectedEof,
        "Worker exited before connecting",
    )
}

fn private_root(root: &Path) -> io::Result<PathBuf> {
    let canonical = root.canonicalize()?;
    let metadata = canonical.metadata()?;
    if !root.is_absolute()
        || root != canonical
        || !metadata.is_dir()
        || metadata.uid() != current_user()
        || metadata.mode() & 0o077 != 0
    {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "Worker launch root must be a private canonical directory",
        ));
    }
    // 工件和 socket 必须经稳定的父目录解析。共享的系统临时目录仅在 sticky
    // 位已设置时允许，其他用户无法在其中替换当前用户拥有的目录项。
    for directory in canonical.ancestors().skip(1) {
        let parent = directory.metadata()?;
        let owner = parent.uid();
        let mode = parent.mode();
        if !parent.is_dir()
            || (owner != 0 && owner != current_user())
            || (mode & 0o022 != 0 && (owner != 0 || mode & 0o1000 == 0))
        {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "Worker launch ancestor permits replacement by another user",
            ));
        }
    }
    Ok(canonical)
}

fn write_worker(staging: &Path, artifact: &[u8]) -> io::Result<(PathBuf, Option<u64>)> {
    let executable = staging.join("worker");
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&executable)?;
    file.write_all(artifact)?;
    file.set_permissions(fs::Permissions::from_mode(0o500))?;
    file.sync_all()?;
    Ok((executable, file.metadata().map(|item| item.len()).ok()))
}

fn current_user() -> u32 {
    // geteuid 不接受用户缓冲区，直接读取当前进程的有效用户。
    unsafe { libc::geteuid() }
}

fn trusted_program(path: &Path) -> io::Result<PathBuf> {
    let unavailable = || {
        io::Error::new(
            io::ErrorKind::Unsupported,
            "a trusted native Worker sandbox is unavailable",
        )
    };
    let resolved = path.canonicalize().map_err(|_| unavailable())?;
    let metadata = resolved.metadata().map_err(|_| unavailable())?;
    if !metadata.is_file()
        || metadata.uid() != 0
        || metadata.mode() & 0o022 != 0
        || metadata.mode() & 0o111 == 0
    {
        return Err(unavailable());
    }
    Ok(resolved)
}

/// 由 pre_exec 在目标进程应用，硬上限防止已隔离 Worker 调高自身地址空间配额。
fn apply_limits(memory: libc::rlim_t) -> io::Result<()> {
    let core = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    let address_space = libc::rlimit {
        rlim_cur: memory,
        rlim_max: memory,
    };
    // setrlimit 只读取栈上的固定结构，失败即阻止执行工件。
    if unsafe {
        libc::setrlimit(libc::RLIMIT_CORE, &core) != 0
            || libc::setrlimit(libc::RLIMIT_AS, &address_space) != 0
    } {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(test)]
#[path = "../../tests/unit/executor/unix_worker/tests.rs"]
mod tests;
