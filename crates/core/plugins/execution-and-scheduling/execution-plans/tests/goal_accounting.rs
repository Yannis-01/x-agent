//! goal 用量核算的测试入口：token 数、预算判定和两个常量。

use agent_runtime_contracts::execution_and_scheduling::UsageSummary;
use codeagent_plugin_execution_plans::goal::accounting::{
    BudgetCheck, CIRCUIT_BREAKER_LIMIT, USAGE_WRITE_THRESHOLD, check_budget, tokens_of,
};

fn usage(prompt: u64, completion: u64) -> UsageSummary {
    UsageSummary {
        prompt_tokens: prompt,
        completion_tokens: completion,
        ..Default::default()
    }
}

#[test]
fn tokens_are_input_plus_output() {
    assert_eq!(tokens_of(&usage(7, 5)), 12);
}

#[test]
fn without_a_budget_the_check_is_always_below() {
    assert_eq!(check_budget(0, None), BudgetCheck::Below);
    assert_eq!(check_budget(u64::MAX, None), BudgetCheck::Below);
}

#[test]
fn the_warning_starts_at_80_percent_and_the_limit_at_100_percent() {
    assert_eq!(check_budget(799, Some(1000)), BudgetCheck::Below);
    assert_eq!(check_budget(800, Some(1000)), BudgetCheck::Warning);
    assert_eq!(check_budget(999, Some(1000)), BudgetCheck::Warning);
    assert_eq!(check_budget(1000, Some(1000)), BudgetCheck::Reached);
    assert_eq!(check_budget(1001, Some(1000)), BudgetCheck::Reached);
}

#[test]
fn the_budget_check_does_not_overflow_on_large_numbers() {
    // u64::MAX * 100 会溢出；判定必须用除法或饱和运算实现。
    assert_eq!(check_budget(u64::MAX, Some(u64::MAX)), BudgetCheck::Reached);
    assert_eq!(check_budget(1, Some(u64::MAX)), BudgetCheck::Below);
}

#[test]
fn the_documented_constants_have_their_values() {
    assert_eq!(USAGE_WRITE_THRESHOLD, 2000);
    assert_eq!(CIRCUIT_BREAKER_LIMIT, 3);
}

// 以下是简报的测试没有覆盖的情况。

#[test]
fn tokens_ignore_requests_and_tool_calls() {
    let usage = UsageSummary {
        model_requests: 9,
        prompt_tokens: 100,
        completion_tokens: 50,
        tool_calls: 7,
    };
    assert_eq!(tokens_of(&usage), 150, "only input and output tokens count");
}

#[test]
fn tokens_add_up_without_overflowing() {
    assert_eq!(
        tokens_of(&usage(u64::MAX, 10)),
        u64::MAX,
        "a sum beyond u64 is capped at u64::MAX"
    );
}
