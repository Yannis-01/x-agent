//! Linux Worker 通过 bubblewrap 隔离挂载、用户、进程和网络命名空间。

#[path = "linux/seccomp.rs"]
mod seccomp;

use super::{apply_limits, trusted_program};
use std::{
    fs::{self, File},
    io::{self, Seek, Write},
    os::fd::AsRawFd,
    path::{Path, PathBuf},
};
use tokio::process::Command;

const BUBBLEWRAP: &str = "/usr/bin/bwrap";
const GUEST_EXECUTABLE: &str = "/worker";
const GUEST_SOCKET: &str = "/run/codeagent-worker.sock";
const SYSTEM_LIBRARIES: &[&str] = &["/lib", "/lib64", "/usr/lib", "/usr/lib64"];

pub(super) struct Launch {
    pub(super) command: Command,
    pub(super) guest_socket: PathBuf,
    _filter: File,
}

pub(super) fn prepare(
    staging: &Path,
    executable: &Path,
    socket: &Path,
    memory_limit: u64,
) -> io::Result<Launch> {
    let mut command = Command::new(trusted_program(Path::new(BUBBLEWRAP))?);
    add_mounts(&mut command, executable, socket);
    let mut filter = tempfile::tempfile_in(staging)?;
    filter.write_all(&seccomp::filter()?)?;
    filter.rewind()?;
    let filter_fd = filter.as_raw_fd();
    command.args(["--seccomp", &filter_fd.to_string(), "--", GUEST_EXECUTABLE]);
    let memory = libc::rlim_t::try_from(u128::from(memory_limit)).map_err(io::Error::other)?;
    // 仅向受信任的 bwrap 传递过滤器描述符，其他宿主句柄在执行时关闭。
    unsafe {
        command.pre_exec(move || {
            if libc::syscall(
                libc::SYS_close_range,
                3u32,
                u32::MAX,
                libc::CLOSE_RANGE_CLOEXEC,
            ) != 0
                || libc::fcntl(filter_fd, libc::F_SETFD, 0) == -1
                || libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) != 0
            {
                return Err(io::Error::last_os_error());
            }
            apply_limits(memory)
        });
    }
    Ok(Launch {
        command,
        guest_socket: GUEST_SOCKET.into(),
        _filter: filter,
    })
}

fn add_mounts(command: &mut Command, executable: &Path, socket: &Path) {
    command.args([
        "--unshare-all",
        "--unshare-user",
        "--disable-userns",
        "--new-session",
        "--die-with-parent",
        "--cap-drop",
        "ALL",
    ]);
    // 只公开系统加载器、共享库、已签名工件及这一条路径式 IPC。
    for &directory in SYSTEM_LIBRARIES {
        if Path::new(directory).is_dir() {
            command.args(["--ro-bind", directory, directory]);
        }
    }
    command
        .arg("--ro-bind")
        .arg(executable)
        .arg(GUEST_EXECUTABLE)
        .arg("--ro-bind")
        .arg(socket)
        .arg(GUEST_SOCKET)
        .args(["--remount-ro", "/.", "--chdir", "/."]);
}

pub(super) fn belongs_to_launch(peer_pid: Option<i32>, launch_pid: u32) -> bool {
    let Some(mut pid) = peer_pid.and_then(|value| u32::try_from(value).ok()) else {
        return false;
    };
    // PID 命名空间可引入沙箱监护进程。检查宿主视角中的父链，拒绝同用户的其他连接。
    for _ in 0..8 {
        if pid == launch_pid {
            return true;
        }
        let Some(parent) = host_parent(pid).filter(|value| *value > 1 && *value != pid) else {
            return false;
        };
        pid = parent;
    }
    false
}

fn host_parent(pid: u32) -> Option<u32> {
    let status = fs::read_to_string(format!("/proc/{pid}/status")).ok()?;
    status
        .lines()
        .find_map(|line| line.strip_prefix("PPid:")?.trim().parse().ok())
}

#[cfg(test)]
#[path = "../../../tests/unit/executor/unix_worker/linux/tests.rs"]
mod tests;
