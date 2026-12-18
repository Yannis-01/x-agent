//! Windows 读取器：进程内存计数与启动时刻取自当前进程句柄，宿主机内存取自系统内存状态。

use crate::collector::reader::{HostMemoryReader, SelfMemoryReader};
use lightweight_memory_monitor_contracts::{HostMemory, ReadError, SelfMemory};
use std::time::{Duration, SystemTime};
use windows_sys::Win32::Foundation::FILETIME;
use windows_sys::Win32::System::ProcessStatus::{
    K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS_EX,
};
use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};

/// 1601-01-01 到 1970-01-01 之间的 100 纳秒间隔数（`FILETIME` 的纪元与 Unix 纪元之差）。
const FILETIME_UNIX_OFFSET: u64 = 116_444_736_000_000_000;
/// 每秒的 100 纳秒间隔数。
const INTERVALS_PER_SECOND: u64 = 10_000_000;

/// 读取 Core 自身进程的内存计数与进程启动时刻。
pub(crate) struct WindowsSelfReader;

/// 读取宿主机内存与交换空间水位。
pub(crate) struct WindowsHostReader;

/// 当前进程的伪句柄；在进程存活期间始终有效。
fn current_process() -> windows_sys::Win32::Foundation::HANDLE {
    // SAFETY: `GetCurrentProcess` has no preconditions and returns a pseudo-handle.
    unsafe { GetCurrentProcess() }
}

impl SelfMemoryReader for WindowsSelfReader {
    fn read(&self) -> Result<SelfMemory, ReadError> {
        let mut counters = PROCESS_MEMORY_COUNTERS_EX {
            cb: std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32,
            PageFaultCount: 0,
            PeakWorkingSetSize: 0,
            WorkingSetSize: 0,
            QuotaPeakPagedPoolUsage: 0,
            QuotaPagedPoolUsage: 0,
            QuotaPeakNonPagedPoolUsage: 0,
            QuotaNonPagedPoolUsage: 0,
            PagefileUsage: 0,
            PeakPagefileUsage: 0,
            PrivateUsage: 0,
        };
        // SAFETY: `counters` is a fully initialised `PROCESS_MEMORY_COUNTERS_EX` whose `cb` holds
        // its own size. The function takes a pointer to the base structure; `PROCESS_MEMORY_COUNTERS_EX`
        // starts with that structure, which is the documented way to request the extended counters.
        let filled = unsafe {
            K32GetProcessMemoryInfo(
                current_process(),
                (&mut counters as *mut PROCESS_MEMORY_COUNTERS_EX)
                    .cast::<windows_sys::Win32::System::ProcessStatus::PROCESS_MEMORY_COUNTERS>(),
                std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32,
            )
        };
        if filled == 0 {
            return Err(ReadError::Unavailable);
        }
        // The structure reports byte counts as `usize`; narrowing can only fail on a 32-bit target.
        let bytes = |value: usize| u64::try_from(value).map_err(|_| ReadError::InvalidValue);
        Ok(SelfMemory {
            resident: bytes(counters.WorkingSetSize)?,
            virtual_size: bytes(counters.PrivateUsage)?,
            resident_peak: Some(bytes(counters.PeakWorkingSetSize)?),
            data: None,
            faults_minor: None,
            faults_major: None,
            faults_total: Some(u64::from(counters.PageFaultCount)),
        })
    }

    fn process_start_time(&self) -> Result<SystemTime, ReadError> {
        let (mut creation, mut exit, mut kernel, mut user) = (
            FILETIME {
                dwLowDateTime: 0,
                dwHighDateTime: 0,
            },
            FILETIME {
                dwLowDateTime: 0,
                dwHighDateTime: 0,
            },
            FILETIME {
                dwLowDateTime: 0,
                dwHighDateTime: 0,
            },
            FILETIME {
                dwLowDateTime: 0,
                dwHighDateTime: 0,
            },
        );
        // SAFETY: the four out-pointers point to initialised `FILETIME` values and the handle
        // denotes the calling process.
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
            return Err(ReadError::Unavailable);
        }
        let intervals =
            (u64::from(creation.dwHighDateTime) << 32) | u64::from(creation.dwLowDateTime);
        let since_unix = intervals
            .checked_sub(FILETIME_UNIX_OFFSET)
            .ok_or(ReadError::InvalidValue)?;
        let since = Duration::new(
            since_unix / INTERVALS_PER_SECOND,
            u32::try_from((since_unix % INTERVALS_PER_SECOND) * 100)
                .map_err(|_| ReadError::InvalidValue)?,
        );
        SystemTime::UNIX_EPOCH
            .checked_add(since)
            .ok_or(ReadError::InvalidValue)
    }
}

impl HostMemoryReader for WindowsHostReader {
    fn read(&self) -> Result<HostMemory, ReadError> {
        let mut status = MEMORYSTATUSEX {
            dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32,
            dwMemoryLoad: 0,
            ullTotalPhys: 0,
            ullAvailPhys: 0,
            ullTotalPageFile: 0,
            ullAvailPageFile: 0,
            ullTotalVirtual: 0,
            ullAvailVirtual: 0,
            ullAvailExtendedVirtual: 0,
        };
        // SAFETY: `status` is a fully initialised `MEMORYSTATUSEX` whose `dwLength` holds its own size.
        let filled = unsafe { GlobalMemoryStatusEx(&mut status) };
        if filled == 0 {
            return Err(ReadError::Unavailable);
        }
        Ok(HostMemory {
            total: status.ullTotalPhys,
            available: status.ullAvailPhys,
            swap_total: Some(status.ullTotalPageFile),
            swap_free: Some(status.ullAvailPageFile),
        })
    }
}
