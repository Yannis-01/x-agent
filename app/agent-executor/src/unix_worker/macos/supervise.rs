//! macOS 在宿主存活描述符关闭后，终止并回收仍由监护进程持有的 Worker。

use std::mem::{MaybeUninit, size_of};

pub(super) fn reap_after_disconnect(child: libc::pid_t, channel: libc::c_int, fd_limit: i32) -> ! {
    // 处于 fork 后的监护分支，仅用异步信号安全的系统函数。在进入监护循环前关闭
    // Rust 启动错误管道的副本，否则主进程会一直等待 exec 的结果。
    unsafe {
        for fd in 3..fd_limit {
            if fd != channel {
                libc::close(fd);
            }
        }
        let mut status = 0;
        let mut poll_fd = libc::pollfd {
            fd: channel,
            events: libc::POLLIN,
            revents: 0,
        };
        loop {
            let exited = libc::waitpid(child, &mut status, libc::WNOHANG);
            if exited == child {
                libc::_exit(if libc::WIFEXITED(status) {
                    libc::WEXITSTATUS(status)
                } else {
                    1
                });
            }
            if exited == -1 {
                if *libc::__error() == libc::EINTR {
                    continue;
                }
                // 本进程是唯一回收方。回收权丧失时不向可能已重用的 PID 发送信号。
                libc::_exit(1);
            }
            let event = libc::poll(&mut poll_fd, 1, 100);
            if event == -1 && *libc::__error() == libc::EINTR {
                continue;
            }
            if event != 0 {
                // 无数据传输约定：可读、挂断或错误均表示终止。直接子进程尚未被回收，
                // 即便已退出，PID 也仍归此子进程所有。
                libc::kill(child, libc::SIGKILL);
                while libc::waitpid(child, &mut status, 0) == -1 && *libc::__error() == libc::EINTR
                {
                }
                libc::_exit(0);
            }
        }
    }
}

pub(super) fn parent_pid(pid: libc::pid_t) -> Option<u32> {
    let mut info = MaybeUninit::<libc::proc_bsdinfo>::uninit();
    let size = size_of::<libc::proc_bsdinfo>() as libc::c_int;
    // 只有内核完整写入 proc_bsdinfo 时才信任父 PID。
    let received = unsafe {
        libc::proc_pidinfo(
            pid,
            libc::PROC_PIDTBSDINFO,
            0,
            info.as_mut_ptr().cast(),
            size,
        )
    };
    if received != size {
        return None;
    }
    Some(unsafe { info.assume_init() }.pbi_ppid)
}
