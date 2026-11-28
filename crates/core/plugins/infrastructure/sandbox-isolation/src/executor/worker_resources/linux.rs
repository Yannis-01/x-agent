//! 只打开认证对端的 procfs 记录。后续复用文件描述符，不按可能重用的 PID 重新查找。

use super::WorkerProcessResources;
use std::{fs::File, os::unix::fs::FileExt};

pub(crate) struct NativeProcess {
    stat: File,
    clock_ticks_per_second: u64,
    page_bytes: u64,
}

impl NativeProcess {
    pub(crate) fn capture(peer_pid: i32, verify_launch: impl FnOnce() -> bool) -> Option<Self> {
        let stat = File::open(format!("/proc/{peer_pid}/stat")).ok()?;
        if !verify_launch() {
            return None;
        }
        // 打开后核对归属并实际读取一次，避免对端退出时捕获无效记录。
        let process = Self {
            stat,
            clock_ticks_per_second: sysconf(libc::_SC_CLK_TCK)?,
            page_bytes: sysconf(libc::_SC_PAGESIZE)?,
        };
        process.read_stat()?;
        Some(process)
    }

    fn read_stat(&self) -> Option<ProcessStat> {
        let mut bytes = [0; 4096];
        let count = self.stat.read_at(&mut bytes, 0).ok()?;
        parse_stat(bytes.get(..count)?)
    }

    pub(super) fn sample(&self) -> WorkerProcessResources {
        self.read_stat()
            .map_or_else(WorkerProcessResources::default, |stat| {
                WorkerProcessResources {
                    cpu_millis: stat.ticks.and_then(|ticks| {
                        u64::try_from(ticks * 1_000 / u128::from(self.clock_ticks_per_second)).ok()
                    }),
                    resident_memory_bytes: stat
                        .resident_pages
                        .and_then(|pages| pages.checked_mul(self.page_bytes)),
                    disk_used_bytes: None,
                }
            })
    }
}

struct ProcessStat {
    ticks: Option<u128>,
    resident_pages: Option<u64>,
}

fn parse_stat(bytes: &[u8]) -> Option<ProcessStat> {
    // comm 可以包含空格、括号和非 UTF-8 字节，所以从最后一个右括号之后解析。
    let end_of_name = bytes.iter().rposition(|byte| *byte == b')')? + 1;
    let mut columns = std::str::from_utf8(&bytes[end_of_name..])
        .ok()?
        .split_ascii_whitespace();
    let state = columns.next()?;
    let user = columns.nth(10)?.parse::<u64>().ok();
    let kernel = columns.next()?.parse::<u64>().ok();
    let pages = columns.nth(8)?.parse::<u64>().ok();
    Some(ProcessStat {
        ticks: user
            .zip(kernel)
            .map(|(left, right)| u128::from(left) + u128::from(right)),
        resident_pages: (!matches!(state, "Z" | "X" | "x"))
            .then_some(pages)
            .flatten(),
    })
}

fn sysconf(name: libc::c_int) -> Option<u64> {
    u64::try_from(unsafe { libc::sysconf(name) })
        .ok()
        .filter(|value| *value != 0)
}

#[cfg(test)]
#[path = "../../../tests/unit/executor/worker_resources/linux/tests.rs"]
mod tests;
