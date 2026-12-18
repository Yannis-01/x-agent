//! Linux 读取器：读取 `/proc/self/status`、`/proc/self/stat`、`/proc/stat` 与 `/proc/meminfo`。

use crate::collector::reader::{HostMemoryReader, SelfMemoryReader};
use crate::platform::procfs;
use lightweight_memory_monitor_contracts::{HostMemory, ReadError, SelfMemory};
use std::time::{Duration, SystemTime};

/// 读取 Core 自身进程的内存计数与进程启动时刻。
pub(crate) struct LinuxSelfReader;

/// 读取宿主机内存与交换空间水位。
pub(crate) struct LinuxHostReader;

fn read_text(path: &str) -> Result<String, ReadError> {
    std::fs::read_to_string(path).map_err(|_| ReadError::Unavailable)
}

impl SelfMemoryReader for LinuxSelfReader {
    fn read(&self) -> Result<SelfMemory, ReadError> {
        let status = procfs::parse_status(&read_text("/proc/self/status")?)?;
        // 缺页次数取不到时只让缺页项缺席，内存计数照常保留。
        let stat = read_text("/proc/self/stat")
            .ok()
            .and_then(|text| procfs::parse_stat(&text).ok());
        Ok(SelfMemory {
            resident: status.resident,
            virtual_size: status.virtual_size,
            resident_peak: status.resident_peak,
            data: status.data,
            faults_minor: stat.as_ref().and_then(|stat| stat.faults_minor),
            faults_major: stat.as_ref().and_then(|stat| stat.faults_major),
            faults_total: stat.as_ref().and_then(procfs::fault_total),
        })
    }

    fn process_start_time(&self) -> Result<SystemTime, ReadError> {
        let stat = procfs::parse_stat(&read_text("/proc/self/stat")?)?;
        let ticks = stat.starttime_ticks.ok_or(ReadError::Unavailable)?;
        let boot = procfs::parse_btime(&read_text("/proc/stat")?)?;
        // SAFETY: `sysconf` only reads a system configuration value and has no preconditions.
        let ticks_per_second = unsafe { libc::sysconf(libc::_SC_CLK_TCK) };
        let hz = u64::try_from(ticks_per_second).map_err(|_| ReadError::Unavailable)?;
        if hz == 0 {
            return Err(ReadError::Unavailable);
        }
        let seconds = ticks / hz;
        let nanos = (ticks % hz) * 1_000_000_000 / hz;
        let since_boot = Duration::new(
            seconds,
            u32::try_from(nanos).map_err(|_| ReadError::InvalidValue)?,
        );
        SystemTime::UNIX_EPOCH
            .checked_add(Duration::from_secs(boot))
            .and_then(|boot_time| boot_time.checked_add(since_boot))
            .ok_or(ReadError::InvalidValue)
    }
}

impl HostMemoryReader for LinuxHostReader {
    fn read(&self) -> Result<HostMemory, ReadError> {
        let info = procfs::parse_meminfo(&read_text("/proc/meminfo")?)?;
        Ok(HostMemory {
            total: info.total,
            // 没有 `MemAvailable` 时整项按不可用处理，不估算。
            available: info.available.ok_or(ReadError::Unavailable)?,
            swap_total: info.swap_total,
            swap_free: info.swap_free,
        })
    }
}
