//! `cleanupPeriodDays` 的取值规则：只有显式配置的正整数才启用定期清理。
//!
//! 这里只测纯函数 [`period_days_from_effective`]：定时触发与配置服务装配在
//! `tests/plugin/codeagent_session_archive.rs` 里用真实插件栈验证。

use serde_json::json;

use super::period_days_from_effective;

#[test]
fn a_missing_key_keeps_the_cleanup_off() {
    assert_eq!(period_days_from_effective(&json!({})), None);
    assert_eq!(
        period_days_from_effective(&json!({ "cleanupPeriodDays": null })),
        None
    );
    assert_eq!(period_days_from_effective(&json!({ "otherKey": 30 })), None);
}

#[test]
fn zero_and_negative_values_keep_the_cleanup_off() {
    assert_eq!(
        period_days_from_effective(&json!({ "cleanupPeriodDays": 0 })),
        None,
        "配置 0 等同于关闭"
    );
    assert_eq!(
        period_days_from_effective(&json!({ "cleanupPeriodDays": -7 })),
        None
    );
}

#[test]
fn values_that_are_not_integers_keep_the_cleanup_off() {
    assert_eq!(
        period_days_from_effective(&json!({ "cleanupPeriodDays": 1.5 })),
        None
    );
    assert_eq!(
        period_days_from_effective(&json!({ "cleanupPeriodDays": "30" })),
        None
    );
    assert_eq!(
        period_days_from_effective(&json!({ "cleanupPeriodDays": true })),
        None
    );
}

#[test]
fn a_positive_integer_is_the_retention_period_in_days() {
    assert_eq!(
        period_days_from_effective(&json!({ "cleanupPeriodDays": 1 })),
        Some(1)
    );
    assert_eq!(
        period_days_from_effective(&json!({ "cleanupPeriodDays": 30 })),
        Some(30)
    );
}
