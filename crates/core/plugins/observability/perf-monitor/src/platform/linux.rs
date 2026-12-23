//! Linux 读取器：RSS 取自 `/proc/self/statm`，CPU 时间取自 `/proc/self/stat` 的用户与内核节拍。

use super::ProcessSample;
use std::time::Duration;

/// 每秒时钟节拍数；取不到时按 100 兜底。
fn clock_ticks_per_second() -> u64 {
    // SAFETY: `sysconf` only reads a system configuration value and has no preconditions.
    let ticks = unsafe { libc::sysconf(libc::_SC_CLK_TCK) };
    u64::try_from(ticks).unwrap_or(100).max(1)
}

/// 把节拍数换算为时长。
fn ticks_duration(ticks: u64) -> Duration {
    let hz = clock_ticks_per_second();
    let seconds = ticks / hz;
    let nanos = (ticks % hz) * 1_000_000_000 / hz;
    Duration::new(seconds, u32::try_from(nanos).unwrap_or(0))
}

/// 读取当前进程的 RSS 与累计 CPU 时间。
pub(crate) fn read_self() -> ProcessSample {
    ProcessSample {
        rss_bytes: resident_bytes(),
        cpu_time: cpu_time(),
    }
}

fn resident_bytes() -> Option<u64> {
    // SAFETY: `sysconf` only reads a system configuration value and has no preconditions.
    let page_size = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
    let page_size = u64::try_from(page_size).ok().filter(|size| *size > 0)?;
    let text = std::fs::read_to_string("/proc/self/statm").ok()?;
    // 第二列是常驻页数。
    let pages: u64 = text.split_whitespace().nth(1)?.parse().ok()?;
    Some(pages * page_size)
}

fn cpu_time() -> Option<Duration> {
    let text = std::fs::read_to_string("/proc/self/stat").ok()?;
    // comm 字段可能含空格；从最后一个右括号之后解析。
    let after_comm = text.rsplit_once(')')?.1;
    let fields: Vec<&str> = after_comm.split_whitespace().collect();
    // state 之后依次是 utime(14)、stime(15)；after_comm 的第 0 项是 state。
    let user: u64 = fields.get(11)?.parse().ok()?;
    let kernel: u64 = fields.get(12)?.parse().ok()?;
    Some(ticks_duration(user + kernel))
}
