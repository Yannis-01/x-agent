//! macOS 读取器：RSS 与累计 CPU 时间取自 `proc_pidinfo` 的 `PROC_PIDTASKINFO` 一次调用。

use super::ProcessSample;
use std::time::Duration;

/// `proc_taskinfo` 的 `pti_resident_size` 与 `pti_total_user`/`pti_total_system`（纳秒）。
#[repr(C)]
struct ProcTaskInfo {
    virtual_size: u64,
    resident_size: u64,
    total_user: u64,
    total_system: u64,
    threads: u64,
    user_time: u64,
    system_time: u64,
    policy: i32,
    faults: i64,
    pageins: i64,
    cow_faults: i64,
    messages_sent: i64,
    messages_received: i64,
    syscalls_mach: i64,
    syscalls_unix: i64,
    csw: i64,
    threadnum: i64,
    vfs_node: i32,
    instruction: u64,
    cpu_time: u64,
    suspend: u64,
    flags: u64,
}

/// `libproc.h` 的 `PROC_PIDTASKINFO` 风味。
const PROC_PIDTASKINFO: libc::c_int = 4;

/// 读取当前进程的 RSS 与累计 CPU 时间。
pub(crate) fn read_self() -> ProcessSample {
    let mut buffer = std::mem::MaybeUninit::<ProcTaskInfo>::zeroed();
    // SAFETY: `buffer` is as large as `ProcTaskInfo`, which the flavor documents; the call
    // writes at most `size_of::<ProcTaskInfo>()` bytes and takes that size as its last argument.
    let written = unsafe {
        libc::proc_pidinfo(
            libc::getpid(),
            PROC_PIDTASKINFO,
            0,
            buffer.as_mut_ptr().cast(),
            std::mem::size_of::<ProcTaskInfo>() as libc::c_int,
        )
    };
    if written <= 0 {
        return ProcessSample::default();
    }
    // SAFETY: a positive result means the whole structure was filled in.
    let info = unsafe { buffer.assume_init() };
    let cpu = Duration::from_nanos(info.total_user.saturating_add(info.total_system));
    ProcessSample {
        rss_bytes: Some(info.resident_size),
        cpu_time: Some(cpu),
    }
}
