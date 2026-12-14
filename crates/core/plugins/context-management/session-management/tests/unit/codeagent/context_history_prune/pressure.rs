//! `pressure` 的单元测试：阈值覆写、预算换算与档位决策。

use super::*;

#[test]
fn parses_threshold_overrides() {
    assert_eq!(
        parse_threshold(Some("0.55"), DEFAULT_SOFT_TRIGGER_PCT),
        0.55_f64
    );
    assert_eq!(
        parse_threshold(Some(" 0.7 "), DEFAULT_HARD_TRIGGER_PCT),
        0.7_f64
    );
    // 非法值回退默认：非数字、越界、非有限值。
    assert_eq!(
        parse_threshold(Some("abc"), DEFAULT_SOFT_TRIGGER_PCT),
        DEFAULT_SOFT_TRIGGER_PCT
    );
    assert_eq!(
        parse_threshold(Some("0"), DEFAULT_SOFT_TRIGGER_PCT),
        DEFAULT_SOFT_TRIGGER_PCT
    );
    assert_eq!(
        parse_threshold(Some("1"), DEFAULT_SOFT_TRIGGER_PCT),
        DEFAULT_SOFT_TRIGGER_PCT
    );
    assert_eq!(
        parse_threshold(Some("NaN"), DEFAULT_SOFT_TRIGGER_PCT),
        DEFAULT_SOFT_TRIGGER_PCT
    );
    assert_eq!(
        parse_threshold(None, DEFAULT_HARD_TRIGGER_PCT),
        DEFAULT_HARD_TRIGGER_PCT
    );
}

#[test]
fn thresholds_fall_back_for_illegal_values() {
    let thresholds = PressureThresholds::new(0.0_f64, 2.0_f64);
    assert_eq!(thresholds.soft(), DEFAULT_SOFT_TRIGGER_PCT);
    assert_eq!(thresholds.hard(), DEFAULT_HARD_TRIGGER_PCT);
    let custom = PressureThresholds::new(0.3_f64, 0.8_f64);
    assert_eq!(custom.soft(), 0.3_f64);
    assert_eq!(custom.hard(), 0.8_f64);
}

#[test]
fn reads_thresholds_from_a_lookup() {
    let thresholds = PressureThresholds::from_lookup(|name| match name {
        ENV_SOFT_TRIGGER_PCT => Some("0.5".to_owned()),
        _ => None,
    });
    assert_eq!(thresholds.soft(), 0.5_f64);
    assert_eq!(thresholds.hard(), DEFAULT_HARD_TRIGGER_PCT);
}

#[test]
fn effective_budget_reserves_output_tokens() {
    assert_eq!(effective_input_budget(200_000_u64, 64_000_u64), 176_000_u64);
    assert_eq!(effective_input_budget(100_000_u64, 8_000_u64), 92_000_u64);
    // 输出预留封顶 24K，且预算至少为 1。
    assert_eq!(effective_input_budget(100_000_u64, 99_000_u64), 76_000_u64);
    assert_eq!(effective_input_budget(0_u64, 0_u64), 1_u64);
    assert_eq!(effective_input_budget(10_000_u64, 10_000_u64), 1_u64);
}

#[test]
fn decides_stages_by_threshold() {
    let thresholds = PressureThresholds::default();
    assert_eq!(
        decide_history_prune_stages(0.39_f64, &thresholds),
        PruneDecision::Noop(NoopReason::BelowThreshold)
    );
    assert_eq!(
        decide_history_prune_stages(0.41_f64, &thresholds),
        PruneDecision::Soft
    );
    assert_eq!(
        decide_history_prune_stages(0.59_f64, &thresholds),
        PruneDecision::Soft
    );
    assert_eq!(
        decide_history_prune_stages(0.61_f64, &thresholds),
        PruneDecision::Hard
    );
    assert_eq!(
        decide_history_prune_stages(f64::NAN, &thresholds),
        PruneDecision::Noop(NoopReason::BelowThreshold)
    );
}

#[test]
fn active_stage_is_sticky() {
    let soft_cycle = CycleState {
        soft_applied: true,
        hard_applied: false,
    };
    // 压力回落到软档以下，已置位的软档仍然生效。
    assert_eq!(
        active_stage(PruneDecision::Noop(NoopReason::BelowThreshold), soft_cycle),
        HistoryPruneStage::Soft
    );
    // 压力升到硬档，取较大者。
    assert_eq!(
        active_stage(PruneDecision::Hard, soft_cycle),
        HistoryPruneStage::Hard
    );
    // 硬档置位后软档决策不能降级。
    let hard_cycle = CycleState {
        soft_applied: true,
        hard_applied: true,
    };
    assert_eq!(
        active_stage(PruneDecision::Soft, hard_cycle),
        HistoryPruneStage::Hard
    );
    assert_eq!(
        active_stage(
            PruneDecision::Noop(NoopReason::BelowThreshold),
            CycleState::default()
        ),
        HistoryPruneStage::None
    );
}
