//! 团队开关的双源判定：命令行参数与环境变量任一为真即开启。

use super::*;

#[test]
fn the_flag_alone_enables_teams() {
    assert!(teams_enabled(true, None));
}

#[test]
fn a_truthy_environment_enables_teams_without_the_flag() {
    for value in ["1", "true", "TRUE", "yes", "on", " on "] {
        assert!(teams_enabled(false, Some(value)), "{value:?} is truthy");
    }
}

#[test]
fn false_values_and_absence_keep_teams_disabled() {
    for value in ["0", "false", "no", "off", "", "abc"] {
        assert!(!teams_enabled(false, Some(value)), "{value:?} is false");
    }
    assert!(!teams_enabled(false, None));
}

#[test]
fn the_provider_overrides_only_the_team_flag() {
    let provider = TeamFlagProvider { inner: None };
    let attributes = FeatureAttributes::default();

    let team = provider
        .evaluate("team.enabled", &attributes)
        .expect("the team flag is always known");
    assert_eq!(team.value, serde_json::Value::Bool(true));
    assert!(provider.has_snapshot());
    assert!(
        provider.evaluate("other.flag", &attributes).is_none(),
        "other flags fall back to the host provider"
    );
}
