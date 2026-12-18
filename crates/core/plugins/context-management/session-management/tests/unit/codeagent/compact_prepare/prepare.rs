//! 前缀 token 下限判定的单元测试。

use super::*;

/// 表驱动：计量成功且不低于下限才通过；低于下限或计量失败都不通过。
#[test]
fn prefix_large_enough_covers_measured_threshold_and_failure() {
    let cases: Vec<(Result<u64, &'static str>, u64, bool)> = vec![
        (Ok(0_u64), 0_u64, true),
        (Ok(20_000_u64), 20_000_u64, true),
        (Ok(19_999_u64), 20_000_u64, false),
        (Ok(1_u64), 20_000_u64, false),
        (Err("meter_unavailable"), 20_000_u64, false),
        (Err("token_estimate_failed"), 0_u64, false),
    ];

    for (measured, minimum, expected) in cases {
        assert_eq!(
            prefix_large_enough(measured, minimum),
            expected,
            "measured = {measured:?}, minimum = {minimum}"
        );
    }
}
