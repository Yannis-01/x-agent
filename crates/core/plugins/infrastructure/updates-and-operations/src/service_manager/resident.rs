//! 常驻服务的连接、刷新与停止编排。

use super::{
    Action, Host, Manager, Receipt, identity, instance_lock_held, native_command, native_query,
    normalized_path,
};
use crate::shared_host::HostOperation;
#[cfg(not(windows))]
use std::process::{Child, Command, Stdio};
use std::{
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};
#[cfg(windows)]
#[path = "resident/windows.rs"]
mod windows;
#[cfg(windows)]
use windows::{Child, spawn};

/// 宿主为 resident 发现协议提供的能力。
pub trait ResidentHost: Host {
    fn request_handoff(&self, dir: &Path, explicit: bool) -> io::Result<Option<Box<dyn Handoff>>>;
    fn drain_timeout(&self, dir: &Path) -> io::Result<Duration>;
    fn confirmed_stop_target(
        &self,
        dir: &Path,
        managed: bool,
        expected: &str,
    ) -> io::Result<PathBuf>;
    fn signal_stop(&self, target: &Path) -> io::Result<()>;
    fn validate_private_directory(&self, dir: &Path) -> io::Result<()>;
    fn provision(&self, dir: &Path) -> io::Result<()>;
    fn reply_to(
        &self,
        dir: &Path,
        managed: bool,
        stop: bool,
        budget: Duration,
        output: &mut dyn Write,
    ) -> io::Result<bool>;
}

/// 持有交接票据直到上一代退出或确认撤回。
pub trait Handoff {
    fn committed_or_withdraw(&self, dir: &Path) -> io::Result<bool>;
}

/// 将自动连接与用户显式操作分开，后者才可改变持久停机状态。
#[derive(Clone, Copy)]
pub enum ResidentAction<'a> {
    Connect,
    Refresh,
    StopUnmanaged,
    OpenStopped(u64),
    Start(Option<u64>),
    Stop {
        expected: Option<u64>,
        expected_boot: Option<&'a str>,
    },
    Restart(Option<u64>),
}

pub fn is_managed(dir: &Path) -> io::Result<bool> {
    Ok(Receipt::new(dir).load()?.is_some())
}

/// 一次 resident 命令请求；参数解析由调用方完成。
pub struct ResidentRequest<'a> {
    pub action: ResidentAction<'a>,
    pub directory: &'a Path,
    pub timeout: Duration,
}

/// 执行 resident 连接、刷新或停止，并把发现协议写入 `output`。
pub fn run(
    request: ResidentRequest<'_>,
    output: &mut dyn Write,
    host: &dyn ResidentHost,
) -> io::Result<()> {
    use ResidentAction::*;
    let ResidentRequest {
        action,
        directory,
        timeout: startup_timeout,
    } = request;
    let mut started = Instant::now();
    let ensure = matches!(action, Connect | Start(_) | OpenStopped(_) | Restart(_));
    let restarting = matches!(action, Restart(_));
    if !directory.is_absolute() {
        return Err(host.invalid());
    }
    if ensure {
        let mut builder = fs::DirBuilder::new();
        builder.recursive(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder.create(directory)?;
    }
    let dir = directory.canonicalize()?;
    #[cfg(unix)]
    if Receipt::new(&dir).load()?.is_none() {
        host.validate_private_directory(&dir)?;
    }
    let mut operation = match HostOperation::acquire(&dir, startup_timeout) {
        Err(error) if ensure && error.kind() == io::ErrorKind::TimedOut => {
            return timeout_reply(output);
        }
        result => result?,
    };
    let registered = Receipt::new(&dir).load()?;
    let managed = registered.is_some();
    let manager = if let Some(expected) = registered {
        let manager = Manager::native(&identity(&normalized_path(&dir)?), &host.native_paths())?;
        manager.verify_execution(&expected.digest, &native_query)?;
        Some(manager)
    } else {
        None
    };
    if restarting && managed {
        return Err(io::Error::other(
            "managed hosts restart through the service manager",
        ));
    }
    let running = operation.control().desired_running;
    let start = match action {
        Start(expected) | Restart(expected) => Some(expected),
        // 同一轮打开可能已由另一个终端完成，不得覆盖排队期间发生的新停机。
        OpenStopped(revision) if !running => Some(Some(revision)),
        _ => None,
    };
    if start.is_some() && !running {
        while instance_lock_held(&dir)? {
            if started.elapsed() >= startup_timeout {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "the previous host is still draining",
                ));
            }
            wait_for_retry(started, startup_timeout);
        }
    }
    // Keep the previous stop durable if the old owner cannot drain.
    if let Some(expected) = start {
        operation.set_running(true, expected)?;
    }
    if ensure {
        operation.require_running()?;
    }
    let stopping = matches!(action, StopUnmanaged | Stop { .. });
    if managed && matches!(action, StopUnmanaged) {
        return Err(io::Error::other(
            "use service-stop for a registered service",
        ));
    }
    let stop_target = match action {
        Stop {
            expected_boot: Some(id),
            ..
        } => Some(host.confirmed_stop_target(&dir, managed, id)?),
        _ => None,
    };
    if stopping {
        let expected = match action {
            Stop { expected, .. } => expected,
            _ => None,
        };
        operation.set_running(false, expected)?;
    }
    if stopping && let Some(manager) = &manager {
        #[cfg(windows)]
        {
            manager.require_windows_task(&native_query)?;
            super::stop_windows(host, &identity(&normalized_path(&dir)?), None)?;
        }
        #[cfg(not(windows))]
        manager.apply(Action::Stop, None, &native_command, &native_query)?;
        let deadline = Instant::now() + Duration::from_secs(90);
        while instance_lock_held(&dir)? {
            if Instant::now() >= deadline {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "shared host is still draining",
                ));
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        return Ok(());
    }
    if ensure && !managed && instance_lock_held(&dir)? {
        let timeout = host.drain_timeout(&dir)?;
        if let Some(handoff) = host.request_handoff(&dir, restarting)? {
            let mut deadline = Instant::now() + timeout;
            let mut committed = false;
            while instance_lock_held(&dir)? {
                if Instant::now() >= deadline {
                    if !committed && handoff.committed_or_withdraw(&dir)? {
                        // The old host has atomically transferred the work.
                        // Allow its normal bounded shutdown to release the lock.
                        committed = true;
                        deadline = Instant::now() + Duration::from_secs(90);
                        continue;
                    }
                    return Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        if committed {
                            "handoff committed: previous host still shutting down"
                        } else {
                            "update_drain_timeout: handoff cancelled"
                        },
                    ));
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            // Only the verified owner can release the instance lock. Keep the
            // lifecycle lock across the entire replacement and first handshake.
            started = Instant::now();
        }
    }
    // A serving owner may cross its idle deadline after the initial probe. Until
    // a start is actually issued, every unsuccessful handshake goes back through
    // discovery under the same lifecycle lock and the original deadline.
    enum Acquisition {
        Discover,
        Starting(Child),
        ManagedStart,
    }
    let mut state = Acquisition::Discover;
    if let Some(manager) = &manager
        && instance_lock_held(&dir)?
    {
        manager.apply(Action::Status, None, &native_command, &native_query)?;
    }
    loop {
        if ensure && started.elapsed() >= startup_timeout {
            return timeout_reply(output);
        }
        match &mut state {
            Acquisition::Discover if (ensure || stopping) && !instance_lock_held(&dir)? => {
                if stopping {
                    return Ok(());
                }
                operation.require_running()?;
                state = if let Some(manager) = &manager {
                    manager.apply(Action::Start, None, &native_command, &native_query)?;
                    Acquisition::ManagedStart
                } else {
                    host.provision(&dir)?;
                    let address = match operation.control().endpoint {
                        Some(address) => address,
                        None => {
                            let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
                            let address = listener.local_addr()?;
                            operation.bind_endpoint(address)?;
                            address
                        }
                    };
                    Acquisition::Starting(spawn(&dir, address)?)
                };
                continue;
            }
            Acquisition::Starting(proc) => {
                if let Some(status) = proc.try_wait()? {
                    return Err(io::Error::other(format!(
                        "resident service exited during startup ({status})"
                    )));
                }
            }
            Acquisition::Discover | Acquisition::ManagedStart => {}
        }
        let remaining = startup_timeout.saturating_sub(started.elapsed());
        let budget = if ensure {
            remaining.min(Duration::from_millis(250))
        } else {
            Duration::from_secs(5).saturating_sub(started.elapsed())
        };
        if let Some(path) = stop_target.as_ref() {
            host.signal_stop(path)?;
            break;
        }
        if host.reply_to(&dir, managed, stopping, budget, output)? {
            break;
        }
        if !ensure {
            return Err(io::Error::other(
                "data directory has no ready resident service",
            ));
        }
        wait_for_retry(started, startup_timeout);
    }
    if stopping {
        let deadline = Instant::now() + Duration::from_secs(90);
        while instance_lock_held(&dir)? {
            if Instant::now() >= deadline {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "resident service is still draining",
                ));
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }
    Ok(())
}

fn timeout_reply(output: &mut dyn Write) -> io::Result<()> {
    serde_json::to_writer(output, "timeout")?;
    Ok(())
}

fn wait_for_retry(started: Instant, timeout: Duration) {
    std::thread::sleep(Duration::from_millis(50).min(timeout.saturating_sub(started.elapsed())));
}

#[cfg(not(windows))]
fn spawn(dir: &std::path::Path, address: std::net::SocketAddr) -> io::Result<Child> {
    let mut cmd = Command::new(std::env::current_exe()?);
    cmd.arg("resident-run")
        .arg("--data-dir")
        .arg(dir)
        .arg("--bind")
        .arg(address.to_string())
        .current_dir(dir)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // SAFETY: setsid is async-signal-safe and takes no locks in the child.
        unsafe {
            cmd.pre_exec(|| {
                rustix::process::setsid()
                    .map(|_| ())
                    .map_err(io::Error::from)
            });
        }
    }
    cmd.spawn()
}
