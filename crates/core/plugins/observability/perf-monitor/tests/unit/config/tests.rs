//! 配置的单元测试：truthy 判定、正数解析与设计默认值。期望值来自 old_perf.md §7。

use crate::config::{
    PerfConfig, is_env_truthy, parse_positive_bytes, parse_positive_count, parse_positive_ms,
};
use std::time::Duration;

/// UT for the truthy switch
/// # Brief
/// Match true/1/yes case-insensitively and reject the other spellings.
#[test]
fn ut_truthy_values_are_matched_case_insensitively() {
    for accepted in ["true", "TRUE", "1", "yes", "Yes", "YES"] {
        assert!(is_env_truthy(accepted), "{accepted:?}");
    }
    for rejected in ["false", "0", "no", "on", "", "abc", " true "] {
        assert!(!is_env_truthy(rejected), "{rejected:?}");
    }
}

/// UT for the interval parsing
/// # Brief
/// Parse positive whole milliseconds and reject zero, negative and malformed values.
#[test]
fn ut_positive_ms_parsing_accepts_only_positive_integers() {
    assert_eq!(
        Some(Duration::from_millis(1000)),
        parse_positive_ms("1000")
    );
    assert_eq!(Some(Duration::from_millis(1)), parse_positive_ms("1"));
    for rejected in ["0", "-1", "abc", "1.5", ""] {
        assert_eq!(None, parse_positive_ms(rejected), "{rejected:?}");
    }
}

/// UT for the bytes and count parsing
/// # Brief
/// Parse positive integers for the file-size and ring-capacity variables.
#[test]
fn ut_positive_bytes_and_count_parsing() {
    assert_eq!(Some(1), parse_positive_bytes("1"));
    assert_eq!(Some(20 * 1024 * 1024), parse_positive_bytes("20971520"));
    assert_eq!(Some(1), parse_positive_count("1"));
    assert_eq!(Some(1000), parse_positive_count("1000"));
    for rejected in ["0", "-1", "abc", ""] {
        assert_eq!(None, parse_positive_bytes(rejected), "{rejected:?}");
        assert_eq!(None, parse_positive_count(rejected), "{rejected:?}");
    }
}

/// UT for the design defaults
/// # Brief
/// Read the default configuration and compare with the legacy values.
#[test]
fn ut_default_config_matches_old_system_defaults() {
    let config = PerfConfig::default();
    assert!(!config.enabled);
    assert_eq!(Duration::from_millis(1000), config.sample_interval);
    assert_eq!(20 * 1024 * 1024, config.max_file_bytes);
    assert_eq!(1000, config.max_ring_events);
    assert!(config.log_path.is_none());
}
