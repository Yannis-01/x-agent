//! 常驻服务的连接、刷新与停止编排。

use super::{
    Action, Manager, NativePaths, Receipt, identity, instance_lock_held, native_command,
    native_query, normalized_path,
};
#[cfg(not(windows))]
use std::process::{Child, Command, Stdio};
use std::{
    fs,
    io::{self, Write},
    path::Path,
    time::{Duration, Instant},
};
#[cfg(windows)]
#[path = "resident/windows.rs"]
mod windows;
#[cfg(windows)]
use windows::spawn;

/// 宿主为 resident 发现协议提供的能力。
pub trait ResidentHost {
    fn invalid(&self) -> io::Error;
    fn native_paths(&self) -> NativePaths;
    fn validate_private_directory(&self, dir: &Path) -> io::Result<()>;
    fn provision(&self, dir: &Path) -> io::Result<()>;
    fn reply_to(
        &self,
        dir: &Path,
        managed: bool,
        stop: bool,
        output: &mut dyn Write,
    ) -> io::Result<bool>;
}

/// 一次 resident 命令请求；参数解析由调用方完成。
pub struct ResidentRequest<'a> {
    pub ensure: bool,
    pub stopping: bool,
    pub directory: &'a Path,
    pub timeout: Duration,
}

/// 执行 resident 连接、刷新或停止，并把发现协议写入 `output`。
pub fn run(
    request: ResidentRequest<'_>,
    output: &mut dyn Write,
    host: &dyn ResidentHost,
) -> io::Result<()> {
    let ResidentRequest {
        ensure,
        stopping,
        directory,
        timeout,
    } = request;
    let started = Instant::now();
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
    let lock = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(dir.join("service-lifecycle.lock"))?;
    if ensure {
        loop {
            if started.elapsed() >= timeout {
                return timeout_reply(output);
            }
            match lock.try_lock() {
                Ok(()) => break,
                Err(fs::TryLockError::WouldBlock) => wait_for_retry(started, timeout),
                Err(error) => return Err(error.into()),
            }
        }
    } else {
        lock.lock()?;
    }
    let registered = Receipt::new(&dir).load()?;
    let managed = registered.is_some();
    let manager = if let Some(expected) = registered {
        let manager = Manager::native(&identity(&normalized_path(&dir)?), &host.native_paths())?;
        manager.verify_execution(&expected.digest, &native_query)?;
        Some(manager)
    } else {
        None
    };
    if stopping && managed {
        return Err(io::Error::other(
            "use service-stop for a registered service",
        ));
    }
    let mut child = None;
    if (ensure || stopping) && !instance_lock_held(&dir)? {
        if stopping {
            return Ok(());
        }
        if started.elapsed() >= timeout {
            return timeout_reply(output);
        }
        if let Some(manager) = manager {
            manager.apply(Action::Start, None, &native_command, &native_query)?;
        } else {
            host.provision(&dir)?;
            child = Some(spawn(&dir)?);
        }
    } else if let Some(manager) = manager {
        manager.apply(Action::Status, None, &native_command, &native_query)?;
    }
    loop {
        if ensure && started.elapsed() >= timeout {
            return timeout_reply(output);
        }
        if let Some(proc) = &mut child
            && let Some(status) = proc.try_wait()?
        {
            return Err(io::Error::other(format!(
                "resident service exited during startup ({status})"
            )));
        }
        if host.reply_to(&dir, managed, stopping, output)? {
            break;
        }
        if !ensure {
            return Err(io::Error::other(
                "data directory has no ready resident service",
            ));
        }
        wait_for_retry(started, timeout);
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
fn spawn(dir: &std::path::Path) -> io::Result<Child> {
    let mut cmd = Command::new(std::env::current_exe()?);
    cmd.arg("resident-run")
        .arg("--data-dir")
        .arg(dir)
        .arg("--bind")
        .arg("127.0.0.1:0")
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
