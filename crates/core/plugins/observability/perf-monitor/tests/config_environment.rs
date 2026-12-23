//! 经真实的环境插件验证五个配置环境变量：默认值、覆写生效、非法取值回退与空路径语义。
//! 期望值来自 old_perf.md §7 的环境变量表。

#[path = "support/mod.rs"]
mod support;

use codeagent_plugin_perf_monitor::PerfConfig;
use std::{path::Path, time::Duration};

fn read_config(data_dir: &Path) -> PerfConfig {
    codeagent_plugin_environment_management::ensure_test_environment();
    PerfConfig::from_environment(data_dir).expect("environment service is available")
}

/// SDV for the untouched defaults
/// # Brief
/// Clear all five variables and compare the resolved configuration.
#[test]
fn sdv_defaults_when_no_variables_are_set() {
    let _guard = support::env::clear();
    let data_dir = Path::new("C:/perf-test/data");
    let config = read_config(data_dir);
    assert!(!config.enabled);
    assert_eq!(Duration::from_millis(1000), config.sample_interval);
    assert_eq!(20 * 1024 * 1024, config.max_file_bytes);
    assert_eq!(1000, config.max_ring_events);
    // 旧系统实测（2026-12-22 调用记录）：logDir 为 <cac>/logs，perf 在其下。
    let expected = data_dir
        .join("logs")
        .join("perf")
        .join(format!("{}.jsonl", std::process::id()));
    assert_eq!(Some(expected), config.log_path);
}

/// SDV for the monitor switch
/// # Brief
/// Set the switch to truthy and falsy spellings and read the resolved flag.
#[test]
fn sdv_monitor_switch_truthy_and_falsy() {
    for truthy in ["true", "1", "YES"] {
        let _guard = support::env::with_variables(Some(truthy), None, None, None, None);
        let config = read_config(Path::new("C:/perf-test/data"));
        assert!(config.enabled, "{truthy:?}");
    }
    let _guard = support::env::with_variables(Some("false"), None, None, None, None);
    let config = read_config(Path::new("C:/perf-test/data"));
    assert!(!config.enabled);
}

/// SDV for the numeric overrides
/// # Brief
/// Override interval, file size and ring capacity, then read them back.
#[test]
fn sdv_numeric_overrides_apply() {
    let _guard =
        support::env::with_variables(None, Some("250"), Some("4096"), Some("42"), None);
    let config = read_config(Path::new("C:/perf-test/data"));
    assert_eq!(Duration::from_millis(250), config.sample_interval);
    assert_eq!(4096, config.max_file_bytes);
    assert_eq!(42, config.max_ring_events);
}

/// SDV for invalid numeric fallback
/// # Brief
/// Set malformed numeric values and compare with the defaults.
#[test]
fn sdv_invalid_numeric_values_fall_back_to_defaults() {
    let _guard = support::env::with_variables(None, Some("abc"), Some("0"), Some("-1"), None);
    let config = read_config(Path::new("C:/perf-test/data"));
    assert_eq!(Duration::from_millis(1000), config.sample_interval);
    assert_eq!(20 * 1024 * 1024, config.max_file_bytes);
    assert_eq!(1000, config.max_ring_events);
}

/// SDV for the log path override
/// # Brief
/// Override the log path with a full path and read it back.
#[test]
fn sdv_log_path_override_applies() {
    let _guard = support::env::with_variables(None, None, None, None, Some("C:/perf-test/x.jsonl"));
    let config = read_config(Path::new("C:/perf-test/data"));
    assert_eq!(Some(Path::new("C:/perf-test/x.jsonl").to_path_buf()), config.log_path);
}

/// SDV for the empty log path
/// # Brief
/// Set the log path to the empty string; file writing is disabled.
#[test]
fn sdv_empty_log_path_disables_file_writing() {
    let _guard = support::env::with_variables(None, None, None, None, Some(""));
    let config = read_config(Path::new("C:/perf-test/data"));
    assert_eq!(None, config.log_path);
}
