//! 前缀 token 下限判定的单元测试。

use super::*;

/// 表驱动：达到下限通过，低于下限报告实际值与下限，计量失败走 `Unavailable`。
#[test]
fn prefix_gate_covers_measured_threshold_and_failure() {
    let cases: Vec<(Result<u64, &'static str>, u64, PrefixGate)> = vec![
        (Ok(0_u64), 0_u64, PrefixGate::Enough),
        (Ok(20_000_u64), 20_000_u64, PrefixGate::Enough),
        (
            Ok(19_999_u64),
            20_000_u64,
            PrefixGate::BelowMinimum {
                tokens: 19_999_u64,
                minimum: 20_000_u64,
            },
        ),
        (
            Ok(1_u64),
            20_000_u64,
            PrefixGate::BelowMinimum {
                tokens: 1_u64,
                minimum: 20_000_u64,
            },
        ),
        (
            Err("meter_unavailable"),
            20_000_u64,
            PrefixGate::Unavailable,
        ),
        (Err("token_estimate_failed"), 0_u64, PrefixGate::Unavailable),
    ];
    for (measured, minimum, expected) in cases {
        let actual = prefix_gate(measured, minimum);
        match (&expected, &actual) {
            (PrefixGate::Enough, PrefixGate::Enough) => {}
            (
                PrefixGate::BelowMinimum {
                    tokens: expected_tokens,
                    minimum: expected_minimum,
                },
                PrefixGate::BelowMinimum { tokens, minimum },
            ) => {
                assert_eq!(tokens, expected_tokens);
                assert_eq!(minimum, expected_minimum);
            }
            (PrefixGate::Unavailable, PrefixGate::Unavailable) => {}
            _ => panic!("下限判定与预期不符：expected={expected:?} actual={actual:?}"),
        }
    }
}

/// 下限为 0 时任何可计量前缀都通过：环境变量解析失败回退默认值之外不再二次拦截。
#[test]
fn zero_minimum_accepts_any_measured_prefix() {
    assert!(matches!(prefix_gate(Ok(0_u64), 0_u64), PrefixGate::Enough));
}
