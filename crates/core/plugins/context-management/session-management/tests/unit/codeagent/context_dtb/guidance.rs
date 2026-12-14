//! 预算指引文案的拼接：模板占位符代入配置数值、system-reminder 包裹、子代理合并串、各
//! checkpoint 提醒的 budget / turns / remaining 占位一致。

use super::*;

use context_management_contracts::context::context_dtb::{
    CheckpointPhase, ConversationTurnState, DynamicTurnConfig,
};

/// 默认配置（25 / 100）。
fn config() -> DynamicTurnConfig {
    DynamicTurnConfig::default()
}

#[test]
fn session_start_guidance_carries_the_configured_numbers() {
    let guidance = format_session_start_guidance(&config());
    assert!(guidance.starts_with("<system-reminder>"));
    assert!(guidance.ends_with("</system-reminder>"));
    assert!(guidance.contains("25"));
    assert!(guidance.contains("100"));
    assert!(guidance.contains("125"));
    assert!(!guidance.contains("{initial}"));
    assert!(!guidance.contains("{additional}"));
    assert!(!guidance.contains("{budget}"));
}

#[test]
fn initial_guidance_carries_the_full_policy() {
    let guidance = format_initial_guidance(&config());
    assert!(guidance.starts_with("<system-reminder>"));
    assert!(guidance.ends_with("</system-reminder>"));
    assert!(guidance.contains("first window 25"));
    assert!(guidance.contains("reserve 100"));
    assert!(guidance.contains("total budget 125"));
}

#[test]
fn subagent_guidance_merges_both_blocks() {
    let config = config();
    let merged = format_subagent_start_guidance(&config);
    let expected = format!(
        "{}\n{}",
        format_session_start_guidance(&config),
        format_initial_guidance(&config)
    );
    assert_eq!(merged, expected);
    assert_eq!(merged.matches("<system-reminder>").count(), 2_usize);
}

#[test]
fn custom_numbers_are_substituted() {
    let config = DynamicTurnConfig {
        enabled: true,
        initial_budget: 7_u32,
        additional_budget: 40_u32,
    };
    let guidance = format_initial_guidance(&config);
    assert!(guidance.contains("first window 7"));
    assert!(guidance.contains("reserve 40"));
    assert!(guidance.contains("total budget 47"));
}

#[test]
fn reserve_start_guidance_reports_the_extended_budget() {
    // 25 轮触发 reserve_start：预算变成 125，剩 100。
    let state = ConversationTurnState {
        tool_turns: 25_u32,
        ..ConversationTurnState::default()
    };
    let guidance = format_checkpoint_guidance(CheckpointPhase::ReserveStart, &state, &config());
    assert!(guidance.contains("25 of 125"));
    assert!(guidance.contains("100 turns remain"));
}

#[test]
fn over_budget_guidance_reports_the_overflow() {
    // 145 轮：名义预算 125，超出 20 轮。
    let state = ConversationTurnState {
        tool_turns: 145_u32,
        ..ConversationTurnState::default()
    };
    let guidance = format_checkpoint_guidance(CheckpointPhase::OverBudget, &state, &config());
    assert!(guidance.contains("145"));
    assert!(guidance.contains("125"));
    assert!(guidance.contains("20 turns over"));
}

#[test]
fn each_checkpoint_guidance_is_wrapped_and_substituted() {
    let config = config();
    for phase in CheckpointPhase::ALL {
        // 用一个已激活储备并超出预算的状态覆盖全部模板（预算 125、轮次 145）。
        let state = ConversationTurnState {
            tool_turns: 145_u32,
            ..ConversationTurnState::default()
        };
        let guidance = format_checkpoint_guidance(phase, &state, &config);
        assert!(
            guidance.starts_with("<system-reminder>"),
            "{} should be reminder-wrapped",
            phase.as_str()
        );
        assert!(
            guidance.ends_with("</system-reminder>"),
            "{} should be reminder-wrapped",
            phase.as_str()
        );
        assert!(
            !guidance.contains('{'),
            "{} should have every placeholder substituted: {guidance}",
            phase.as_str()
        );
        assert!(
            guidance.contains("145"),
            "{} should report the used turns",
            phase.as_str()
        );
        assert!(
            guidance.contains("125"),
            "{} should report the current budget",
            phase.as_str()
        );
    }
}

#[test]
fn checkpoint_templates_are_unique_per_phase() {
    let mut seen = std::collections::BTreeSet::new();
    for phase in CheckpointPhase::ALL {
        assert!(
            seen.insert(checkpoint_template(phase)),
            "{} must have its own template",
            phase.as_str()
        );
    }
}
