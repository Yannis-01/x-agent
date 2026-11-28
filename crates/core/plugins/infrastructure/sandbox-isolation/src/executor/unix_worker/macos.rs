//! macOS Worker 使用系统 Seatbelt 配置，以固定规则启动签名工件。

#[path = "macos/supervise.rs"]
mod supervise;

use super::{apply_limits, trusted_program};
use std::{
    io,
    os::{fd::AsRawFd, unix::net::UnixStream},
    path::{Path, PathBuf},
};
use tokio::process::Command;

const SANDBOX_EXEC: &str = "/usr/bin/sandbox-exec";
const PROFILE: &str = include_str!("macos/worker.sb");

pub(super) struct Launch {
    pub(super) command: Command,
    pub(super) guest_socket: PathBuf,
    pub(super) liveness: UnixStream,
    _monitor: UnixStream,
}

pub(super) fn prepare(
    staging: &Path,
    executable: &Path,
    socket: &Path,
    memory_limit: u64,
) -> io::Result<Launch> {
    let mut command = Command::new(trusted_program(Path::new(SANDBOX_EXEC))?);
    let worker = parameter("CODEAGENT_EXECUTABLE", executable)?;
    let endpoint = parameter("CODEAGENT_SOCKET", socket)?;
    command
        .args(["-p", PROFILE, "-D", &worker, "-D", &endpoint])
        .arg(executable)
        .current_dir(staging);
    let memory = libc::rlim_t::try_from(u128::from(memory_limit)).map_err(io::Error::other)?;
    // 使用进入 fork 前的系统描述符上限，标记宿主描述符为执行时关闭。
    let fd_limit = unsafe { libc::sysconf(libc::_SC_OPEN_MAX) };
    if !(3..=1_048_576).contains(&fd_limit) {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "descriptor bound unavailable",
        ));
    }
    let (liveness, monitor) = UnixStream::pair()?;
    let monitor_fd = monitor.as_raw_fd();
    let fd_limit = i32::try_from(fd_limit).map_err(io::Error::other)?;
    // fork 与 exec 之间仅调用系统函数，无堆分配或跨线程同步。
    unsafe {
        command.pre_exec(move || {
            if libc::setsid() == -1 || libc::signal(libc::SIGCHLD, libc::SIG_DFL) == libc::SIG_ERR {
                return Err(io::Error::last_os_error());
            }
            // 监护进程只保留父进程存活描述符，为 Worker 保留独立 PID 和回收权。
            let child = libc::fork();
            if child == -1 {
                return Err(io::Error::last_os_error());
            }
            if child > 0 {
                supervise::reap_after_disconnect(child, monitor_fd, fd_limit);
            }
            for fd in 3..fd_limit {
                if libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) == -1 {
                    let error = io::Error::last_os_error();
                    if error.raw_os_error() != Some(libc::EBADF) {
                        return Err(error);
                    }
                }
            }
            apply_limits(memory)
        });
    }
    Ok(Launch {
        command,
        guest_socket: socket.to_owned(),
        liveness,
        _monitor: monitor,
    })
}

fn parameter(name: &str, path: &Path) -> io::Result<String> {
    // 路径作为参数值传给固定脚本，避免插入可执行的 Seatbelt 表达式。
    let path = path.to_str().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "Seatbelt path must be valid UTF-8",
        )
    })?;
    Ok(format!("{name}={path}"))
}

pub(super) fn belongs_to_launch(peer_pid: Option<i32>, launch_pid: u32) -> bool {
    peer_pid.is_some_and(|pid| supervise::parent_pid(pid) == Some(launch_pid))
}

#[cfg(test)]
#[path = "../../../tests/unit/executor/unix_worker/macos/tests.rs"]
mod tests;
