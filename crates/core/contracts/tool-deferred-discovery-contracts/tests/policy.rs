//! Mode resolution and threshold rules of the deferral policy.

use tool_deferred_discovery_contracts::{
    DEFAULT_AUTO_PERCENT, ToolSearchMode, auto_enabled, auto_percent, resolve_mode,
};

/// UT for the kill switch outranking an explicit opt-out.
///
/// # Brief
///
/// `auto` is parsed first, but the kill switch is checked before it.
#[test]
fn resolve_kill_switch_forces_standard() {
    for enable in ["false", "auto", "auto:50", "1", "auto:0"] {
        assert_eq!(
            resolve_mode(Some(enable), Some("1")),
            ToolSearchMode::Standard,
            "ENABLE_TOOL_SEARCH={enable}"
        );
    }
}

/// UT for `auto:0` meaning always defer.
///
/// # Brief
///
/// Zero percent defers even an empty set, so it is the always mode.
#[test]
fn resolve_auto_zero_is_always() {
    assert_eq!(resolve_mode(Some("auto:0"), None), ToolSearchMode::Always);
}

/// UT for `auto:100` meaning no deferral.
///
/// # Brief
///
/// At 100 percent nothing can reach the threshold except a full window.
#[test]
fn resolve_auto_hundred_is_standard() {
    assert_eq!(
        resolve_mode(Some("auto:100"), None),
        ToolSearchMode::Standard
    );
}

/// UT for values above the range clamping to no deferral.
///
/// # Brief
///
/// The percent is clamped before the endpoint check.
#[test]
fn resolve_auto_clamped_to_hundred_is_standard() {
    assert_eq!(
        resolve_mode(Some("auto:150"), None),
        ToolSearchMode::Standard
    );
}

/// UT for the interior of the auto range.
///
/// # Brief
///
/// `auto` and every percent from 1 to 99 select auto mode.
#[test]
fn resolve_auto_mid_values_are_auto() {
    for enable in ["auto", "auto:1", "auto:50", "auto:99"] {
        assert_eq!(
            resolve_mode(Some(enable), None),
            ToolSearchMode::Auto,
            "ENABLE_TOOL_SEARCH={enable}"
        );
    }
}

/// UT for out-of-range percents after clamping.
///
/// # Brief
///
/// Above 100 clamps to 100, below 0 clamps to 0.
#[test]
fn resolve_auto_clamps_out_of_range() {
    assert_eq!(
        resolve_mode(Some("auto:101"), None),
        ToolSearchMode::Standard
    );
    assert_eq!(resolve_mode(Some("auto:-5"), None), ToolSearchMode::Always);
}

/// UT for `parseInt`-style percent parsing.
///
/// # Brief
///
/// A leading sign is honored and trailing non-digits are ignored.
#[test]
fn resolve_auto_accepts_sign_and_truncates_decimal() {
    for enable in ["auto:+20", "auto:20.9"] {
        assert_eq!(
            resolve_mode(Some(enable), None),
            ToolSearchMode::Auto,
            "ENABLE_TOOL_SEARCH={enable}"
        );
        assert_eq!(
            auto_percent(Some(enable)),
            20,
            "ENABLE_TOOL_SEARCH={enable}"
        );
    }
}

/// UT for an unparsable auto percent.
///
/// # Brief
///
/// `auto:abc` is still an auto request and falls back to the default percent.
#[test]
fn resolve_auto_unparsable_is_auto() {
    assert_eq!(resolve_mode(Some("auto:abc"), None), ToolSearchMode::Auto);
    assert_eq!(auto_percent(Some("auto:abc")), DEFAULT_AUTO_PERCENT);
}

/// UT for every truthy value.
///
/// # Brief
///
/// Case and surrounding whitespace are ignored.
#[test]
fn resolve_truthy_values_are_always() {
    for enable in ["1", "true", "YES", "on", " TRUE "] {
        assert_eq!(
            resolve_mode(Some(enable), None),
            ToolSearchMode::Always,
            "ENABLE_TOOL_SEARCH={enable}"
        );
    }
}

/// UT for every defined-falsy value.
///
/// # Brief
///
/// Case and surrounding whitespace are ignored.
#[test]
fn resolve_defined_falsy_values_are_standard() {
    for enable in ["0", "false", "no", "off", " OFF "] {
        assert_eq!(
            resolve_mode(Some(enable), None),
            ToolSearchMode::Standard,
            "ENABLE_TOOL_SEARCH={enable}"
        );
    }
}

/// UT for unset and blank values.
///
/// # Brief
///
/// An unset, empty or whitespace-only variable defers by default.
#[test]
fn resolve_unset_and_blank_are_always() {
    for enable in [None, Some(""), Some(" ")] {
        assert_eq!(
            resolve_mode(enable, None),
            ToolSearchMode::Always,
            "ENABLE_TOOL_SEARCH={enable:?}"
        );
    }
}

/// UT for a value in neither truthy set.
///
/// # Brief
///
/// `maybe` matches no set and falls through to the default.
#[test]
fn resolve_unrecognized_value_is_always() {
    assert_eq!(resolve_mode(Some("maybe"), None), ToolSearchMode::Always);
}

/// UT for the default auto percent.
///
/// # Brief
///
/// Unset, bare `auto` and an unparsable percent all use 10.
#[test]
fn auto_percent_defaults_to_ten() {
    for enable in [None, Some("auto"), Some("auto:abc")] {
        assert_eq!(auto_percent(enable), 10, "ENABLE_TOOL_SEARCH={enable:?}");
    }
}

/// UT for clamping the auto percent.
///
/// # Brief
///
/// Above and below the range are clamped, in-range values are kept.
#[test]
fn auto_percent_clamps_and_keeps_in_range() {
    assert_eq!(auto_percent(Some("auto:150")), 100);
    assert_eq!(auto_percent(Some("auto:-1")), 0);
    assert_eq!(auto_percent(Some("auto:37")), 37);
}

/// UT for a volume exactly at the threshold.
///
/// # Brief
///
/// 10 percent of 20000 is 2000, and reaching it is enough.
#[test]
fn auto_enabled_at_threshold_is_true() {
    assert!(auto_enabled(2000, 20000, 10));
}

/// UT for a volume just below the threshold.
///
/// # Brief
///
/// 1999 is below 2000, so nothing is deferred.
#[test]
fn auto_enabled_below_threshold_is_false() {
    assert!(!auto_enabled(1999, 20000, 10));
}

/// UT for the threshold using integer division.
///
/// # Brief
///
/// 10 percent of 19999 is 1999.9, which floors to 1999.
#[test]
fn auto_enabled_uses_floor() {
    assert!(auto_enabled(1999, 19999, 10));
}

/// UT for a zero percent.
///
/// # Brief
///
/// The threshold is 0, so even an empty set defers.
#[test]
fn auto_enabled_zero_percent_defers_empty_set() {
    assert!(auto_enabled(0, 20000, 0));
}

/// UT for an empty deferrable set under the default percent.
///
/// # Brief
///
/// An empty set never reaches a positive threshold.
#[test]
fn auto_enabled_empty_set_below_threshold_is_false() {
    assert!(!auto_enabled(0, 20000, 10));
}
