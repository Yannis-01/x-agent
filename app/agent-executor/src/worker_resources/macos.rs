//! macOS 同时核对监护父进程与启动时间，并用内核退出事件封住 PID 重用窗口。

use super::WorkerProcessResources;
use std::{
    mem::{MaybeUninit, size_of},
    os::fd::{AsRawFd, FromRawFd, OwnedFd},
    ptr,
    sync::Mutex,
};

pub(crate) struct NativeProcess {
    pid: i32,
    parent: u32,
    started: (u64, u64),
    exit: Mutex<ExitWatch>,
}

impl NativeProcess {
    pub(crate) fn capture(pid: i32, parent: u32) -> Option<Self> {
        let before = task_info(pid, parent)?;
        let mut exit = ExitWatch::register(pid)?;
        let after = task_info(pid, parent)?;
        let started = start_time(&before);
        if start_time(&after) != started || !exit.running() {
            return None;
        }
        Some(Self {
            pid,
            parent,
            started,
            exit: Mutex::new(exit),
        })
    }

    pub(super) fn sample(&self) -> WorkerProcessResources {
        self.read().unwrap_or_default()
    }

    fn read(&self) -> Option<WorkerProcessResources> {
        // 串行读取和消费一次性 NOTE_EXIT，多个状态请求不能漏掉同一退出事件。
        let mut exit = self.exit.lock().ok()?;
        if !exit.running() {
            return None;
        }
        let metrics = task_info(self.pid, self.parent)?;
        if start_time(&metrics) != self.started || !exit.running() {
            return None;
        }
        let info = metrics.ptinfo;
        let nanos = u128::from(info.pti_total_user) + u128::from(info.pti_total_system);
        Some(WorkerProcessResources {
            cpu_millis: u64::try_from(nanos / 1_000_000).ok(),
            resident_memory_bytes: Some(info.pti_resident_size),
            disk_used_bytes: None,
        })
    }
}

fn task_info(pid: i32, parent: u32) -> Option<libc::proc_taskallinfo> {
    let mut info = MaybeUninit::<libc::proc_taskallinfo>::uninit();
    let size = size_of::<libc::proc_taskallinfo>() as libc::c_int;
    let count = unsafe {
        libc::proc_pidinfo(
            pid,
            libc::PROC_PIDTASKALLINFO,
            0,
            info.as_mut_ptr().cast(),
            size,
        )
    };
    if count != size {
        return None;
    }
    let info = unsafe { info.assume_init() };
    (info.pbsd.pbi_ppid == parent && i32::try_from(info.pbsd.pbi_pid).ok() == Some(pid))
        .then_some(info)
}

fn start_time(info: &libc::proc_taskallinfo) -> (u64, u64) {
    (info.pbsd.pbi_start_tvsec, info.pbsd.pbi_start_tvusec)
}

struct ExitWatch {
    queue: OwnedFd,
    exited: bool,
}

impl ExitWatch {
    fn register(pid: i32) -> Option<Self> {
        let fd = unsafe { libc::kqueue() };
        if fd < 0 {
            return None;
        }
        let queue = unsafe { OwnedFd::from_raw_fd(fd) };
        if unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) } != 0 {
            return None;
        }
        let change = libc::kevent {
            ident: usize::try_from(pid).ok()?,
            filter: libc::EVFILT_PROC,
            flags: libc::EV_ADD | libc::EV_ONESHOT,
            fflags: libc::NOTE_EXIT,
            data: 0,
            udata: ptr::null_mut(),
        };
        if unsafe { libc::kevent(fd, &change, 1, ptr::null_mut(), 0, ptr::null()) } < 0 {
            return None;
        }
        Some(Self {
            queue,
            exited: false,
        })
    }

    fn running(&mut self) -> bool {
        if self.exited {
            return false;
        }
        let mut event = MaybeUninit::<libc::kevent>::uninit();
        let deadline = libc::timespec {
            tv_sec: 0,
            tv_nsec: 0,
        };
        loop {
            let count = unsafe {
                libc::kevent(
                    self.queue.as_raw_fd(),
                    ptr::null(),
                    0,
                    event.as_mut_ptr(),
                    1,
                    &deadline,
                )
            };
            if count == -1
                && std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted
            {
                continue;
            }
            self.exited = count != 0;
            return !self.exited;
        }
    }
}
