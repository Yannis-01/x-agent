//! 平台读取的冒烟测试：三个受支持平台都应给出 RSS 与 CPU 时间。

use crate::platform::read_self;

/// UT for the real platform read
/// # Brief
/// Read the current process once and check that both values are present.
#[test]
fn ut_read_self_reports_rss_and_cpu_time() {
    let sample = read_self();
    assert!(sample.rss_bytes.unwrap_or(0) > 0, "rss is reported");
    assert!(sample.cpu_time.is_some(), "cpu time is reported");
}

/// UT for repeated reads
/// # Brief
/// Read twice in a row; the CPU time does not decrease.
#[test]
fn ut_read_self_cpu_time_is_monotonic() {
    let first = read_self().cpu_time;
    let second = read_self().cpu_time;
    assert!(first <= second, "cpu time does not decrease");
}
