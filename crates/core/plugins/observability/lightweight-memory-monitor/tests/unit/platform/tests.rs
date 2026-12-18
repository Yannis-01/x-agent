//! procfs 文本解析与缺页汇总值的单元测试；在全平台运行，不读取真实的 procfs。
//! 期望值来自 procfs(5) 的字段定义与变更 design.md「Test Design」。

use crate::platform::procfs;
use lightweight_memory_monitor_contracts::ReadError;

/// UT for the status parser
/// # Brief
/// Parse a `/proc/self/status` excerpt and compare the byte values converted from kB.
#[test]
fn ut_parse_status_extracts_kb_fields() {
    let status = procfs::parse_status(
        "Name:\tcodeagent\nVmHWM:\t  20000 kB\nVmRSS:\t   12345 kB\nVmData:\t   4096 kB\nVmSize:\t 999999 kB\nThreads:\t8\n",
    )
    .unwrap();
    assert_eq!(12345 * 1024, status.resident);
    assert_eq!(Some(20000 * 1024), status.resident_peak);
    assert_eq!(999999 * 1024, status.virtual_size);
    assert_eq!(Some(4096 * 1024), status.data);
}

/// UT for a status text without the resident line
/// # Brief
/// Parse a text that has no `VmRSS` line and expect `Unavailable`.
#[test]
fn ut_parse_status_rejects_missing_rss() {
    assert_eq!(
        Err(ReadError::Unavailable),
        procfs::parse_status("Name:\tcodeagent\nVmSize:\t 1 kB\n")
    );
}

/// UT for a status text with a non-numeric value
/// # Brief
/// Parse a `VmRSS` line whose value is not a number and expect `InvalidValue`.
#[test]
fn ut_parse_status_rejects_non_numeric_value() {
    assert_eq!(
        Err(ReadError::InvalidValue),
        procfs::parse_status("VmRSS:\t abc kB\nVmSize:\t 1 kB\n")
    );
}

/// UT for the stat parser and the page-fault total
/// # Brief
/// Parse a `/proc/self/stat` line whose command name contains spaces and parentheses.
#[test]
fn ut_linux_fault_total_is_the_sum_of_parts() {
    // Field numbers: 10 minflt = 5, 12 majflt = 1, 22 starttime = 987654.
    let stat = procfs::parse_stat(
        "42 (code (agent) x) S 0 1 2 3 4 5 5 0 1 0 10 20 0 0 0 0 8 0 987654 999999",
    )
    .unwrap();
    assert_eq!(Some(5), stat.faults_minor);
    assert_eq!(Some(1), stat.faults_major);
    assert_eq!(Some(987654), stat.starttime_ticks);
    assert_eq!(Some(6), procfs::fault_total(&stat));
}

/// UT for a stat text with an unparsable major-fault count
/// # Brief
/// Parse a stat line whose `majflt` field is not a number; the total stays absent.
#[test]
fn ut_fault_total_is_absent_when_a_part_is_missing() {
    let stat =
        procfs::parse_stat("42 (x) S 0 1 2 3 4 5 5 0 x 0 10 20 0 0 0 0 8 0 987654 999999").unwrap();
    assert_eq!(Some(5), stat.faults_minor);
    assert_eq!(None, stat.faults_major);
    assert_eq!(None, procfs::fault_total(&stat));
}

/// UT for a stat text without a command name
/// # Brief
/// Parse a text that has no closing parenthesis and expect `Unavailable`.
#[test]
fn ut_parse_stat_rejects_text_without_command_name() {
    assert_eq!(Err(ReadError::Unavailable), procfs::parse_stat("garbage"));
}

/// UT for the meminfo parser
/// # Brief
/// Parse a `/proc/meminfo` excerpt and compare the byte values converted from kB.
#[test]
fn ut_parse_meminfo_extracts_kb_fields() {
    let info = procfs::parse_meminfo(
        "MemTotal:\t       100 kB\nMemFree:\t 1 kB\nMemAvailable:\t 60 kB\nSwapTotal:\t20 kB\nSwapFree:\t15 kB\n",
    )
    .unwrap();
    assert_eq!(100 * 1024, info.total);
    assert_eq!(Some(60 * 1024), info.available);
    assert_eq!(Some(20 * 1024), info.swap_total);
    assert_eq!(Some(15 * 1024), info.swap_free);
}

/// UT for a meminfo text without swap lines
/// # Brief
/// Parse a text that only has `MemTotal`; the optional fields stay absent.
#[test]
fn ut_parse_meminfo_allows_missing_optional_lines() {
    let info = procfs::parse_meminfo("MemTotal:\t100 kB\n").unwrap();
    assert_eq!(100 * 1024, info.total);
    assert_eq!(None, info.available);
    assert_eq!(None, info.swap_total);
    assert_eq!(None, info.swap_free);
}

/// UT for a meminfo text without the total line
/// # Brief
/// Parse a text that has no `MemTotal` line and expect `Unavailable`.
#[test]
fn ut_parse_meminfo_rejects_missing_total() {
    assert_eq!(
        Err(ReadError::Unavailable),
        procfs::parse_meminfo("MemFree: 1 kB\n")
    );
}

/// UT for the boot-time parser
/// # Brief
/// Find the `btime` line among other lines and read the seconds since the epoch.
#[test]
fn ut_parse_btime_reads_boot_seconds() {
    assert_eq!(
        Ok(1734456789),
        procfs::parse_btime("cpu  1 2 3 4 5 6 7 8 9 10\nbtime 1734456789\nprocesses 9\n")
    );
}

/// UT for a stat text without boot time
/// # Brief
/// Parse a `/proc/stat` excerpt without `btime` and expect `Unavailable`.
#[test]
fn ut_parse_btime_rejects_missing_value() {
    assert_eq!(
        Err(ReadError::Unavailable),
        procfs::parse_btime("cpu  1 2 3\n")
    );
}
