//! 预算阈值状态机（`record_response_turn`）的边界值：默认配置 25 / 100 代入文档给出的具体值，
//! 并逐个 checkpoint 断言「命中轮次」与「相邻轮次不命中」。

use super::*;

use context_management_contracts::context::context_dtb::{
    CheckpointPhase, ConversationTurnState, DynamicTurnConfig,
};

/// 默认配置（initial=25 / additional=100）的生效值。
fn default_config() -> DynamicTurnConfig {
    DynamicTurnConfig::default()
}

/// 逐轮推进，返回每一轮的 checkpoint（下标 0 对应第 1 轮）。
fn phases(config: &DynamicTurnConfig, turns: u32) -> Vec<Option<CheckpointPhase>> {
    let mut state = ConversationTurnState::default();
    (0..turns)
        .map(|_| record_response_turn(&mut state, config))
        .collect()
}

/// 取第 `turn` 轮（1 起）命中的 checkpoint。
fn phase_at(config: &DynamicTurnConfig, turn: u32) -> Option<CheckpointPhase> {
    let mut state = ConversationTurnState::default();
    let mut phase = None;
    for _ in 0..turn {
        phase = record_response_turn(&mut state, config);
    }
    phase
}

#[test]
fn default_thresholds_match_the_design_table() {
    let config = default_config();
    assert_eq!(midpoint_turns(&config), 13_u32);
    assert_eq!(low_turns(&config), 5_u32);
    assert_eq!(reserve_mid_turns(&config), 50_u32);
    assert_eq!(reserve_low_turns(&config), 20_u32);
    assert_eq!(reserve_critical_turns(&config), 5_u32);
    assert_eq!(over_budget_interval(&config), 20_u32);
}

#[test]
fn first_window_checkpoints_fire_at_documented_turns() {
    let config = default_config();
    assert_eq!(phase_at(&config, 13_u32), Some(CheckpointPhase::Midpoint));
    assert_eq!(phase_at(&config, 20_u32), Some(CheckpointPhase::Low));
    assert_eq!(
        phase_at(&config, 24_u32),
        Some(CheckpointPhase::PreExtension)
    );
    assert_eq!(
        phase_at(&config, 25_u32),
        Some(CheckpointPhase::ReserveStart)
    );
}

#[test]
fn neighbors_of_first_window_checkpoints_stay_silent() {
    let config = default_config();
    for turn in [12_u32, 14_u32, 19_u32, 21_u32, 23_u32] {
        assert_eq!(
            phase_at(&config, turn),
            None,
            "turn {turn} should stay silent"
        );
    }
}

#[test]
fn reserve_start_activates_the_reserve_window() {
    let config = default_config();
    let mut state = ConversationTurnState::default();
    for _ in 0..24_u32 {
        record_response_turn(&mut state, &config);
    }
    assert_eq!(current_budget(&state, &config), 25_u32);
    assert!(!is_extended(&state, &config));
    // 第 25 轮还剩 0 轮：激活储备后预算变成 initial + additional。
    assert_eq!(
        record_response_turn(&mut state, &config),
        Some(CheckpointPhase::ReserveStart)
    );
    assert_eq!(state.tool_turns, 25_u32);
    assert_eq!(
        state.last_reminder_phase,
        CheckpointPhase::ReserveStart.code()
    );
    // 激活发生在这一轮：下一轮起预算按 initial + additional 计算，且不会误判成 exhausted。
    assert!(!is_extended(&state, &config));
    assert_eq!(
        record_response_turn(&mut state, &config),
        None,
        "the first reserve turn must not be reported as exhausted"
    );
    assert!(is_extended(&state, &config));
    assert_eq!(current_budget(&state, &config), 125_u32);
    assert_eq!(remaining_turns(&state, &config), 99_i64);
}

#[test]
fn reserve_window_checkpoints_fire_at_documented_turns() {
    let config = default_config();
    assert_eq!(phase_at(&config, 75_u32), Some(CheckpointPhase::ReserveMid));
    assert_eq!(
        phase_at(&config, 105_u32),
        Some(CheckpointPhase::ReserveLow)
    );
    assert_eq!(
        phase_at(&config, 120_u32),
        Some(CheckpointPhase::ReserveCritical)
    );
    assert_eq!(
        phase_at(&config, 124_u32),
        Some(CheckpointPhase::PreExtension)
    );
    assert_eq!(phase_at(&config, 125_u32), Some(CheckpointPhase::Exhausted));
}

#[test]
fn reserve_window_neighbors_stay_silent() {
    let config = default_config();
    for turn in [
        74_u32, 76_u32, 104_u32, 106_u32, 119_u32, 121_u32, 123_u32, 126_u32,
    ] {
        assert_eq!(
            phase_at(&config, turn),
            None,
            "turn {turn} should stay silent"
        );
    }
}

#[test]
fn over_budget_reminds_every_period_after_the_budget_runs_out() {
    let config = default_config();
    assert_eq!(
        phase_at(&config, 145_u32),
        Some(CheckpointPhase::OverBudget)
    );
    assert_eq!(
        phase_at(&config, 165_u32),
        Some(CheckpointPhase::OverBudget)
    );
    assert_eq!(phase_at(&config, 146_u32), None);
    assert_eq!(phase_at(&config, 164_u32), None);
}

#[test]
fn every_checkpoint_is_reachable_with_the_default_config() {
    let config = default_config();
    let phases = phases(&config, 165_u32);
    for expected in CheckpointPhase::ALL {
        assert!(
            phases.contains(&Some(expected)),
            "checkpoint {} should fire with the default config",
            expected.as_str()
        );
    }
}

#[test]
fn custom_budget_scales_every_threshold() {
    let config = DynamicTurnConfig {
        enabled: true,
        initial_budget: 10_u32,
        additional_budget: 200_u32,
    };
    assert_eq!(midpoint_turns(&config), 5_u32);
    assert_eq!(low_turns(&config), 2_u32);
    assert_eq!(reserve_mid_turns(&config), 100_u32);
    assert_eq!(reserve_low_turns(&config), 40_u32);
    assert_eq!(reserve_critical_turns(&config), 5_u32);
    assert_eq!(over_budget_interval(&config), 40_u32);

    assert_eq!(phase_at(&config, 5_u32), Some(CheckpointPhase::Midpoint));
    assert_eq!(phase_at(&config, 8_u32), Some(CheckpointPhase::Low));
    assert_eq!(
        phase_at(&config, 10_u32),
        Some(CheckpointPhase::ReserveStart)
    );
    assert_eq!(
        phase_at(&config, 110_u32),
        Some(CheckpointPhase::ReserveMid)
    );
    assert_eq!(
        phase_at(&config, 170_u32),
        Some(CheckpointPhase::ReserveLow)
    );
    assert_eq!(phase_at(&config, 210_u32), Some(CheckpointPhase::Exhausted));
    assert_eq!(
        phase_at(&config, 250_u32),
        Some(CheckpointPhase::OverBudget)
    );
}

#[test]
fn reserve_critical_is_capped_at_five_turns() {
    let config = DynamicTurnConfig {
        enabled: true,
        initial_budget: 5_u32,
        additional_budget: 1_000_u32,
    };
    assert_eq!(reserve_critical_turns(&config), 5_u32);
    assert_eq!(over_budget_interval(&config), 200_u32);
}
