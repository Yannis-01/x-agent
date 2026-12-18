//! macOS 读取器：进程内存计数与启动时刻取自 `proc_pidinfo`，宿主机内存取自 `sysctl` 与 `host_statistics64`。
//! 全部系统接口都来自 `libc`，不手写绑定；签名已对照 `libproc.h`、`sysctl.h` 与 `mach/host_info.h` 核对。

use crate::collector::reader::{HostMemoryReader, SelfMemoryReader};
use lightweight_memory_monitor_contracts::{HostMemory, ReadError, SelfMemory};
use std::time::{Duration, SystemTime};

/// 读取 Core 自身进程的内存计数与进程启动时刻。
pub(crate) struct MacSelfReader;

/// 读取宿主机内存与交换空间水位。
pub(crate) struct MacHostReader;

/// 以 `flavor` 调用 `proc_pidinfo` 取得当前进程的一项信息；系统调用失败时返回空。
fn pid_info<T>(flavor: libc::c_int) -> Option<T> {
    let mut buffer = std::mem::MaybeUninit::<T>::zeroed();
    // SAFETY: `buffer` is as large as `T`, which is the structure that `flavor` documents; the call
    // writes at most `size_of::<T>()` bytes into it and takes the size as its last argument.
    let written = unsafe {
        libc::proc_pidinfo(
            libc::getpid(),
            flavor,
            0,
            buffer.as_mut_ptr().cast(),
            std::mem::size_of::<T>() as libc::c_int,
        )
    };
    if written <= 0 {
        return None;
    }
    // SAFETY: a positive result means the whole structure was filled in.
    Some(unsafe { buffer.assume_init() })
}

/// 以管理信息库名调用 `sysctl` 取得一个定长的值；失败或长度不符时返回空。
fn sysctl_value<T>(name: &mut [libc::c_int]) -> Option<T> {
    let mut value = std::mem::MaybeUninit::<T>::zeroed();
    let mut length = std::mem::size_of::<T>();
    // SAFETY: `value` is as large as `T`; `length` initially holds that size and the call writes
    // at most that many bytes into `value`. `name` is only read.
    let result = unsafe {
        libc::sysctl(
            name.as_mut_ptr(),
            name.len() as libc::c_uint,
            value.as_mut_ptr().cast(),
            &mut length,
            std::ptr::null_mut(),
            0,
        )
    };
    if result != 0 || length != std::mem::size_of::<T>() {
        return None;
    }
    // SAFETY: the call succeeded and reported that it wrote exactly `size_of::<T>()` bytes.
    Some(unsafe { value.assume_init() })
}

/// 宿主机的空闲页数与非活跃页数之和；语义约定对 `available` 的定义就是这一估计值。
fn free_and_inactive_pages() -> Option<u64> {
    let mut statistics: libc::vm_statistics64 = unsafe { std::mem::zeroed() };
    let mut count = libc::HOST_VM_INFO64_COUNT;
    // SAFETY: `statistics` is zero-initialised and `count` holds the documented element count;
    // the structure contains plain integers, so all-zero bytes are a valid value.
    let result = unsafe {
        libc::host_statistics64(
            libc::mach_host_self(),
            libc::HOST_VM_INFO64,
            (&mut statistics as *mut libc::vm_statistics64).cast(),
            &mut count,
        )
    };
    if result != libc::KERN_SUCCESS {
        return None;
    }
    // The structure is packed: fields are copied by value, never borrowed.
    Some(u64::from(statistics.free_count) + u64::from(statistics.inactive_count))
}

impl SelfMemoryReader for MacSelfReader {
    fn read(&self) -> Result<SelfMemory, ReadError> {
        let info: libc::proc_taskinfo =
            pid_info(libc::PROC_PIDTASKINFO).ok_or(ReadError::Unavailable)?;
        Ok(SelfMemory {
            resident: info.pti_resident_size,
            virtual_size: info.pti_virtual_size,
            // macOS 不提供峰值驻留内存，也不采集缺页次数。
            resident_peak: None,
            data: None,
            faults_minor: None,
            faults_major: None,
            faults_total: None,
        })
    }

    fn process_start_time(&self) -> Result<SystemTime, ReadError> {
        let info: libc::proc_bsdinfo =
            pid_info(libc::PROC_PIDTBSDINFO).ok_or(ReadError::Unavailable)?;
        SystemTime::UNIX_EPOCH
            .checked_add(Duration::from_secs(info.pbi_start_tvsec))
            .ok_or(ReadError::InvalidValue)
    }
}

impl HostMemoryReader for MacHostReader {
    fn read(&self) -> Result<HostMemory, ReadError> {
        let total: u64 =
            sysctl_value(&mut [libc::CTL_HW, libc::HW_MEMSIZE]).ok_or(ReadError::Unavailable)?;
        let page_size: u32 =
            sysctl_value(&mut [libc::CTL_HW, libc::HW_PAGESIZE]).ok_or(ReadError::Unavailable)?;
        let pages = free_and_inactive_pages().ok_or(ReadError::Unavailable)?;
        let available = pages
            .checked_mul(u64::from(page_size))
            .ok_or(ReadError::InvalidValue)?;
        let swap: libc::xsw_usage =
            sysctl_value(&mut [libc::CTL_VM, libc::VM_SWAPUSAGE]).ok_or(ReadError::Unavailable)?;
        Ok(HostMemory {
            total,
            available: Some(available),
            swap_total: Some(swap.xsu_total),
            swap_free: Some(swap.xsu_avail),
        })
    }
}
