//! 各平台读取器的组件测试：读取测试进程自身的计数，核对任何存活进程都满足的不等式。
//! 本机是 Windows 时只有 Windows 分支被编译；其余分支在对应系统上运行。

use crate::platform::{host_memory_reader, self_memory_reader};
use std::time::{Duration, SystemTime};

/// 测试进程的启动时刻不早于 2020-09-13，用来识别把其他时间量当成启动时刻的错误。
const EARLIEST_PLAUSIBLE_START: SystemTime = SystemTime::UNIX_EPOCH;

/// SDV for the Windows readers
/// # Brief
/// Read the counters of the test process and the host, then check the invariants of a live process.
#[cfg(target_os = "windows")]
#[test]
fn sdv_windows_readers_return_plausible_values() {
    let memory = self_memory_reader().read().unwrap();
    assert!(memory.resident > 0);
    assert!(memory.virtual_size > 0);
    assert!(
        memory
            .resident_peak
            .is_some_and(|peak| peak >= memory.resident)
    );
    assert_eq!(None, memory.faults_minor);
    assert_eq!(None, memory.faults_major);
    // Windows 只有一个缺页总数。
    assert!(memory.faults_total.is_some());
    let start = self_memory_reader().process_start_time().unwrap();
    assert!(start >= EARLIEST_PLAUSIBLE_START + Duration::from_secs(1_600_000_000));
    assert!(start <= SystemTime::now());
    let host = host_memory_reader().read().unwrap();
    assert!(host.total > 0);
    assert!(host.available <= host.total);
    assert!(
        host.swap_free
            .zip(host.swap_total)
            .is_some_and(|(free, total)| free <= total)
    );
}

/// SDV for the Linux readers
/// # Brief
/// Read the counters of the test process and the host, then check the invariants of a live process.
#[cfg(target_os = "linux")]
#[test]
fn sdv_linux_readers_return_plausible_values() {
    let memory = self_memory_reader().read().unwrap();
    assert!(memory.resident > 0);
    assert!(memory.virtual_size > memory.resident);
    assert!(
        memory
            .resident_peak
            .is_some_and(|peak| peak >= memory.resident)
    );
    let minor = memory.faults_minor.unwrap();
    let major = memory.faults_major.unwrap();
    assert_eq!(Some(minor + major), memory.faults_total);
    let start = self_memory_reader().process_start_time().unwrap();
    assert!(start >= EARLIEST_PLAUSIBLE_START + Duration::from_secs(1_600_000_000));
    assert!(start <= SystemTime::now());
    let host = host_memory_reader().read().unwrap();
    assert!(host.total > 0);
    assert!(host.available <= host.total);
}

/// SDV for the macOS readers
/// # Brief
/// Read the counters of the test process and the host, then check the invariants of a live process.
#[cfg(target_os = "macos")]
#[test]
fn sdv_mac_readers_return_plausible_values() {
    let memory = self_memory_reader().read().unwrap();
    assert!(memory.resident > 0);
    assert!(memory.virtual_size > 0);
    // macOS 不提供峰值驻留内存，也不采集缺页次数。
    assert_eq!(None, memory.resident_peak);
    assert_eq!(None, memory.faults_total);
    let start = self_memory_reader().process_start_time().unwrap();
    assert!(start >= EARLIEST_PLAUSIBLE_START + Duration::from_secs(1_600_000_000));
    assert!(start <= SystemTime::now());
    let host = host_memory_reader().read().unwrap();
    assert!(host.total > 0);
    assert!(host.available <= host.total);
}
