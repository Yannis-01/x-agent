//! 配置的单元测试：设计默认值、开关与间隔的严格解析、范围校验。期望值来自变更 design.md「Test Design」。

use crate::plugin::config::{
    ConfigError, MemoryMonitorConfig, parse_interval_seconds, parse_switch,
};
use std::time::Duration;

/// UT for the design defaults
/// # Brief
/// Read the default configuration and compare it with the design values.
#[test]
fn ut_default_config_matches_design() {
    let config = MemoryMonitorConfig::default();
    assert!(!config.sampling_enabled);
    assert_eq!(Duration::from_secs(30), config.sampling_interval);
    assert!(!config.host_memory_enabled);
    assert_eq!(Ok(()), config.validate());
}

/// UT for the switch values
/// # Brief
/// Parse the four accepted spellings and six rejected spellings.
#[test]
fn ut_switch_values_are_parsed_strictly() {
    assert_eq!(Some(true), parse_switch("true"));
    assert_eq!(Some(true), parse_switch("1"));
    assert_eq!(Some(false), parse_switch("false"));
    assert_eq!(Some(false), parse_switch("0"));
    for rejected in ["yes", "", "TRUE", " true ", "on", "True"] {
        assert_eq!(None, parse_switch(rejected), "{rejected:?}");
    }
}

/// UT for the interval boundaries
/// # Brief
/// Parse the two boundaries of the accepted range and six values outside it.
#[test]
fn ut_interval_variable_boundaries_are_accepted() {
    assert_eq!(Some(Duration::from_secs(1)), parse_interval_seconds("1"));
    assert_eq!(Some(Duration::from_secs(60)), parse_interval_seconds("60"));
    for rejected in ["0", "61", "abc", "1.5", "", "-1"] {
        assert_eq!(None, parse_interval_seconds(rejected), "{rejected:?}");
    }
}

/// UT for the interval validation
/// # Brief
/// Validate the two boundaries and the first value on either side of the range.
#[test]
fn ut_validate_rejects_intervals_outside_the_range() {
    let with = |seconds| MemoryMonitorConfig {
        sampling_interval: seconds,
        ..MemoryMonitorConfig::default()
    };
    assert_eq!(Ok(()), with(Duration::from_secs(1)).validate());
    assert_eq!(Ok(()), with(Duration::from_secs(60)).validate());
    assert_eq!(
        Err(ConfigError::IntervalOutOfRange),
        with(Duration::from_millis(999)).validate()
    );
    assert_eq!(
        Err(ConfigError::IntervalOutOfRange),
        with(Duration::from_secs(60) + Duration::from_millis(1)).validate()
    );
}
