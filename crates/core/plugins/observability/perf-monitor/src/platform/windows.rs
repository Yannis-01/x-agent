//! Windows 读取器：RSS 取自进程内存计数，CPU 时间取自进程时间的用户与内核累加。

use super::ProcessSample;
use std::time::Duration;
use windows_sys::Win32::Foundation::FILETIME;
use windows_sys::Win32::System::ProcessStatus::{
    K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS,
};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};

/// 100 纳秒间隔数每秒。
const INTERVALS_PER_SECOND: u64 = 10_000_000;

/// 当前进程的伪句柄；在进程存活期间始终有效。
fn current_process() -> windows_sys::Win32::Foundation::HANDLE {
    // SAFETY: `GetCurrentProcess` has no preconditions and returns a pseudo-handle.
    unsafe { GetCurrentProcess() }
}

/// 把 FILETIME 换算为时长；字段是按 100 纳秒间隔计的无符号数。
fn filetime_duration(value: FILETIME) -> Option<Duration> {
    let intervals = (u64::from(value.dwHighDateTime) << 32) | u64::from(value.dwLowDateTime);
    let seconds = intervals / INTERVALS_PER_SECOND;
    let nanos = (intervals % INTERVALS_PER_SECOND) * 100;
    u32::try_from(nanos).ok().map(|nanos| Duration::new(seconds, nanos))
}

/// 读取当前进程的 RSS 与累计 CPU 时间。
pub(crate) fn read_self() -> ProcessSample {
    let rss = resident_bytes();
    let cpu = cpu_time();
    ProcessSample {
        rss_bytes: rss,
        cpu_time: cpu,
    }
}

fn resident_bytes() -> Option<u64> {
    let mut counters = PROCESS_MEMORY_COUNTERS {
        cb: std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
        PageFaultCount: 0,
        PeakWorkingSetSize: 0,
        WorkingSetSize: 0,
        QuotaPeakPagedPoolUsage: 0,
        QuotaPagedPoolUsage: 0,
        QuotaPeakNonPagedPoolUsage: 0,
        QuotaNonPagedPoolUsage: 0,
        PagefileUsage: 0,
        PeakPagefileUsage: 0,
    };
    // SAFETY: `counters` is fully initialised and `cb` holds its size, which the function checks.
    let filled = unsafe { K32GetProcessMemoryInfo(current_process(), &mut counters, counters.cb) };
    (filled != 0).then(|| counters.WorkingSetSize as u64)
}

fn cpu_time() -> Option<Duration> {
    let mut creation = FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    };
    let mut exit = FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    };
    let mut kernel = FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    };
    let mut user = FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    };
    // SAFETY: all four structures are fully initialised `FILETIME` values; the pseudo-handle
    // of the current process is always valid for `GetProcessTimes`.
    let filled = unsafe {
        GetProcessTimes(
            current_process(),
            &mut creation,
            &mut exit,
            &mut kernel,
            &mut user,
        )
    };
    if filled == 0 {
        return None;
    }
    let kernel = filetime_duration(kernel)?;
    let user = filetime_duration(user)?;
    Some(kernel + user)
}
