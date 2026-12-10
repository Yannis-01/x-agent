//! goal 续推判断的测试入口：`decide` 按判断表逐项判断（纯函数）；两个监听器经过真实的事件
//! 分发与 `GoalService` 配合（集成，见本文件后半部分）。

#[path = "support/mod.rs"]
mod support;

use agent_runtime_contracts::execution_and_scheduling::{
    AgentId, InputOrigin, LoopLimits, LoopOutcome, UsageSummary,
};
use agent_runtime_contracts::services::execution_and_scheduling::events::{
    LoopLifecycleWaterfall, RunContinuation, RunContinuationInput,
};
use codeagent_plugin_execution_plans::goal::continuation::{
    BUDGET_NOTICE, Decision, KIND_CONTINUATION, decide,
};
use codeagent_plugin_execution_plans::goal::state::{Goal, GoalStatus};
use context_management_contracts::transcript::transcript::GoalLatestEvaluation;
use cordis_plugin_sdk::Listener;
use serde_json::Value;
use std::sync::Arc;
use support::Harness;
use support::{input, sample_goal};

fn subagent_input() -> RunContinuationInput {
    let mut input = input(LoopOutcome::Completed, InputOrigin::User, false);
    let mut context = (*input.agent_context).clone();
    context.parent_agent_id = Some(AgentId::new("parent"));
    input.agent_context = Arc::new(context);
    input
}

fn system_input() -> RunContinuationInput {
    input(
        LoopOutcome::Completed,
        InputOrigin::System {
            plugin: "goal".into(),
            kind: KIND_CONTINUATION.into(),
        },
        false,
    )
}

fn with_status(mut goal: Goal, status: GoalStatus) -> Goal {
    goal.status = status;
    goal
}

#[test]
fn step_1_a_subagent_session_is_never_continued() {
    assert_eq!(
        decide(&subagent_input(), Some(sample_goal()), true),
        Decision::Stop { goal: None }
    );
}

#[test]
fn step_2_a_session_without_a_goal_is_never_continued() {
    assert_eq!(
        decide(
            &input(LoopOutcome::Completed, InputOrigin::User, false),
            None,
            true
        ),
        Decision::Stop { goal: None }
    );
}

#[test]
fn step_3_after_a_restart_a_system_input_does_not_revive_the_goal() {
    assert_eq!(
        decide(&system_input(), Some(sample_goal()), false),
        Decision::Stop { goal: None }
    );
    assert!(
        matches!(
            decide(
                &input(LoopOutcome::Completed, InputOrigin::User, false),
                Some(sample_goal()),
                false
            ),
            Decision::Continue { .. }
        ),
        "the user's own input re-activates the goal"
    );
}

#[test]
fn step_4_an_interrupt_during_the_inquiry_pauses_the_goal() {
    let decided = decide(
        &input(LoopOutcome::Completed, InputOrigin::User, true),
        Some(sample_goal()),
        true,
    );
    let Decision::Stop { goal: Some(goal) } = decided else {
        panic!("a cancelled inquiry stops and pauses the goal");
    };
    assert_eq!(goal.status, GoalStatus::Paused);
    assert_eq!(goal.revision, 2);
}

#[test]
fn step_5_an_abort_during_the_run_pauses_the_goal() {
    let mut input = input(LoopOutcome::Interrupted, InputOrigin::User, false);
    input.abort_requested = true;
    let Decision::Stop { goal: Some(goal) } = decide(&input, Some(sample_goal()), true) else {
        panic!("an aborted run stops and pauses the goal");
    };
    assert_eq!(goal.status, GoalStatus::Paused);
}

#[test]
fn step_6_a_failed_stopped_or_interrupted_run_pauses_the_goal() {
    for outcome in [
        LoopOutcome::Failed,
        LoopOutcome::Stopped,
        LoopOutcome::Interrupted,
    ] {
        let decided = decide(
            &input(outcome.clone(), InputOrigin::User, false),
            Some(sample_goal()),
            true,
        );
        let Decision::Stop { goal: Some(goal) } = decided else {
            panic!("{outcome:?} must stop and pause the goal");
        };
        assert_eq!(goal.status, GoalStatus::Paused, "{outcome:?}");
    }
}

#[test]
fn a_stopped_run_because_the_context_is_full_pauses_the_goal() {
    let mut input = input(LoopOutcome::Stopped, InputOrigin::User, false);
    input.report.stop_reason =
        Some(agent_runtime_contracts::execution_and_scheduling::StopReason::ContextLimitReached);
    assert!(matches!(
        decide(&input, Some(sample_goal()), true),
        Decision::Stop { goal: Some(goal) } if goal.status == GoalStatus::Paused
    ));
}

#[test]
fn step_7_a_goal_waiting_for_evaluation_is_never_continued() {
    assert_eq!(
        decide(
            &input(LoopOutcome::Completed, InputOrigin::User, false),
            Some(with_status(sample_goal(), GoalStatus::Complete)),
            true
        ),
        Decision::Stop { goal: None }
    );
}

#[test]
fn step_8_a_goal_that_is_not_active_does_not_continue() {
    for status in [GoalStatus::Paused, GoalStatus::BudgetLimited] {
        assert_eq!(
            decide(
                &input(LoopOutcome::Completed, InputOrigin::User, false),
                Some(with_status(sample_goal(), status)),
                true
            ),
            Decision::Stop { goal: None }
        );
    }
}

#[test]
fn step_9_a_reached_budget_stops_the_goal_and_marks_it_budget_limited() {
    // 预算 1000，这次 Run 用了 15 个 token。
    let mut goal = sample_goal();
    goal.tokens_used = 990;
    let decided = decide(
        &input(LoopOutcome::Completed, InputOrigin::User, false),
        Some(goal),
        true,
    );
    let Decision::Stop { goal: Some(goal) } = decided else {
        panic!("a reached budget stops the goal");
    };
    assert_eq!(goal.status, GoalStatus::BudgetLimited);
    assert_eq!(goal.tokens_used, 1005);
}

#[test]
fn step_9_a_goal_under_its_budget_still_includes_this_run_in_the_usage() {
    let mut goal = sample_goal();
    goal.tokens_used = 200;
    let decided = decide(
        &input(LoopOutcome::Completed, InputOrigin::User, false),
        Some(goal),
        true,
    );
    let Decision::Continue { prompt, .. } = decided else {
        panic!("a goal under its budget continues");
    };
    assert!(prompt.contains("<goal_objective>"));
    // 这次 Run 用了 15 个 token：续推消息告诉模型的已用 token 包含它们，剩余额度也相应减少。
    assert!(prompt.contains("已用 token：215"), "{prompt}");
    assert!(prompt.contains("剩余 token：785"), "{prompt}");
}

#[test]
fn step_10_three_idle_rounds_in_a_row_pause_the_goal() {
    let mut input = input(LoopOutcome::Completed, InputOrigin::User, false);
    input.report.usage.tool_calls = 0;
    let mut goal = sample_goal();
    goal.idle_rounds = 2;
    let decided = decide(&input, Some(goal), true);
    let Decision::Stop { goal: Some(goal) } = decided else {
        panic!("the third idle round trips the breaker");
    };
    assert_eq!(goal.status, GoalStatus::Paused);
}

#[test]
fn step_10_a_round_with_tool_calls_resets_the_idle_count() {
    let mut input = input(LoopOutcome::Completed, InputOrigin::User, false);
    input.report.usage.tool_calls = 4;
    let mut goal = sample_goal();
    goal.idle_rounds = 2;
    let decided = decide(&input, Some(goal), true);
    let Decision::Continue { limits, meta, .. } = decided else {
        panic!("a round with tool calls is not idle");
    };
    assert_eq!(limits, LoopLimits::default());
    assert_eq!(
        meta.get("inputPlugin").and_then(serde_json::Value::as_str),
        Some("goal")
    );
    assert_eq!(
        meta.get("inputKind").and_then(serde_json::Value::as_str),
        Some(KIND_CONTINUATION)
    );
}

#[test]
fn a_continuation_prompt_carries_the_wrapped_objective_and_the_last_evaluation_reason() {
    let mut goal = sample_goal();
    goal.latest_evaluation = Some(GoalLatestEvaluation {
        result: "needs_revision".into(),
        reason: "测试尚未通过".into(),
        evaluated_at: 1,
    });
    let Decision::Continue { prompt, .. } = decide(
        &input(LoopOutcome::Completed, InputOrigin::User, false),
        Some(goal.clone()),
        true,
    ) else {
        panic!("an active goal with budget left continues");
    };
    assert_eq!(prompt.matches(&goal.objective).count(), 1);
    assert!(prompt.contains("测试尚未通过"));
}

#[test]
fn an_idle_round_below_the_limit_is_counted_on_the_goal_only_when_it_continues() {
    // 没有工具调用、未到熔断：续推。空转计数由监听器写入目标，`decide` 返回的 Continue 不带目标。
    let mut input = input(LoopOutcome::Completed, InputOrigin::User, false);
    input.report.usage.tool_calls = 0;
    assert!(matches!(
        decide(&input, Some(sample_goal()), true),
        Decision::Continue { .. }
    ));
}

#[test]
fn a_subagent_session_is_checked_before_anything_else() {
    // 子代理会话即使带着目标、Run 失败，也不改动目标。
    let mut input = subagent_input();
    input.report.outcome = LoopOutcome::Failed;
    assert_eq!(
        decide(&input, Some(sample_goal()), true),
        Decision::Stop { goal: None }
    );
}

// 以下是简报的测试没有覆盖的情况。

#[test]
fn a_run_that_stops_for_any_reason_pauses_the_goal() {
    // 设计 4.2.4 节：八种停止原因不逐个区分，一律转为暂停。
    use agent_runtime_contracts::execution_and_scheduling::StopReason;
    let reasons = [
        StopReason::MaxTurns,
        StopReason::MaxTokens,
        StopReason::MaxToolCalls,
        StopReason::MaxContinuations,
        StopReason::UnknownUsage,
        StopReason::ContextLimitReached,
        StopReason::RecoveryExhausted,
        StopReason::StopHookBlocked,
    ];
    for reason in reasons {
        let mut input = input(LoopOutcome::Stopped, InputOrigin::User, false);
        input.report.stop_reason = Some(reason.clone());
        let decided = decide(&input, Some(sample_goal()), true);
        assert!(
            matches!(
                &decided,
                Decision::Stop { goal: Some(goal) } if goal.status == GoalStatus::Paused
            ),
            "{reason:?} pauses the goal"
        );
    }
}

#[test]
fn a_pausing_decision_changes_only_the_status_the_usage_and_the_revision() {
    let before = sample_goal();
    let Decision::Stop { goal: Some(after) } = decide(
        &input(LoopOutcome::Failed, InputOrigin::User, false),
        Some(before.clone()),
        true,
    ) else {
        panic!("a failed run pauses the goal");
    };
    assert_eq!(after.revision, before.revision + 1);
    // 改动的只有三处：状态、这次 Run 的用量（15 个 token）和版本号。
    let mut expected = before;
    expected.status = GoalStatus::Paused;
    expected.tokens_used += 15;
    expected.revision += 1;
    assert_eq!(after, expected);
}

#[test]
fn a_reached_budget_is_checked_before_the_idle_round_breaker() {
    // 预算触顶时目标转的是 budget_limited，不是熔断的暂停：预算在前。
    let mut input = input(LoopOutcome::Completed, InputOrigin::User, false);
    input.report.usage.tool_calls = 0;
    let mut goal = sample_goal();
    goal.tokens_used = 1_000;
    goal.idle_rounds = 5;
    assert!(matches!(
        decide(&input, Some(goal), true),
        Decision::Stop { goal: Some(goal) } if goal.status == GoalStatus::BudgetLimited
    ));
}

#[test]
fn a_goal_without_a_budget_is_never_stopped_by_its_usage() {
    let mut goal = sample_goal();
    goal.token_budget = None;
    goal.tokens_used = u64::MAX;
    assert!(matches!(
        decide(
            &input(LoopOutcome::Completed, InputOrigin::User, false),
            Some(goal),
            true
        ),
        Decision::Continue { .. }
    ));
}

#[test]
fn a_continuation_only_carries_the_two_source_markers() {
    let Decision::Continue { meta, .. } = decide(
        &input(LoopOutcome::Completed, InputOrigin::User, false),
        Some(sample_goal()),
        true,
    ) else {
        panic!("an active goal continues");
    };
    assert_eq!(meta.len(), 2, "{meta:?}");
}

// ---------------------------------------------------------------------------
// 两个监听器：经过真实的事件分发与业务接口
// ---------------------------------------------------------------------------

fn turn_usage(tokens: u64) -> UsageSummary {
    UsageSummary {
        prompt_tokens: tokens,
        completion_tokens: 0,
        tool_calls: 1,
        ..Default::default()
    }
}

#[tokio::test]
async fn elapsed_time_is_added_to_the_goal_on_every_turn() {
    let harness = Harness::new().with_goal(sample_goal()).await;
    harness.after_turn_end_for(turn_usage(100), 30).await;
    harness.after_turn_end_for(turn_usage(100), 45).await;
    assert_eq!(harness.goal().await.unwrap().time_used_seconds, 75);
}

#[tokio::test]
async fn the_warning_at_80_percent_neither_changes_the_goal_nor_sets_a_notice() {
    let mut goal = sample_goal();
    goal.token_budget = Some(1000);
    goal.tokens_used = 700;
    let meta = support::FakeSessionMeta::new();
    let harness = Harness::new().with_goal(goal).with_meta(meta.clone()).await;
    let notice = harness.after_turn_end_for(turn_usage(120), 1).await;
    assert_eq!(notice, None);
    let current = harness.goal().await.unwrap();
    assert_eq!(current.status, GoalStatus::Active);
    // 这一轮的 120 个 token 已核算（700 + 120 = 820，到达 80% 的告警线），但没有写入元数据：
    // 告警只记日志，不触发写入。
    assert_eq!(current.tokens_used, 820);
    assert_eq!(
        meta.writes(),
        0,
        "usage below the write threshold is not persisted"
    );
}

#[tokio::test]
async fn the_time_a_goal_spends_paused_is_not_counted() {
    let harness = Harness::new().with_goal(sample_goal()).await;
    harness.after_turn_end_for(turn_usage(10), 40).await;
    harness.service().pause(&"s".into()).await.unwrap();
    harness.advance_clock(600);
    harness.service().resume(&"s".into()).await.unwrap();
    harness.after_turn_end_for(turn_usage(10), 25).await;
    assert_eq!(harness.goal().await.unwrap().time_used_seconds, 65);
}

#[tokio::test]
async fn the_listener_continues_with_a_wrapped_objective_and_saves_the_usage() {
    let harness = Harness::new().with_goal(sample_goal()).activated().await;
    let decided = harness
        .inquire(input(LoopOutcome::Completed, InputOrigin::User, false))
        .await;
    let RunContinuation::Continue {
        prompt,
        meta,
        limits,
    } = decided
    else {
        panic!("an active goal continues");
    };
    assert!(prompt.text.contains("<goal_objective>"));
    assert_eq!(
        meta.get("inputPlugin").and_then(Value::as_str),
        Some("goal")
    );
    assert_eq!(limits, LoopLimits::default());
}

#[tokio::test]
async fn the_listener_reconciles_the_usage_with_the_run_report() {
    // 询问之前没有任何按 Turn 的累加，所以这次 Run 的全部用量（15 个 token）在校正时补上。
    let harness = Harness::new().with_goal(sample_goal()).activated().await;
    harness
        .inquire(input(LoopOutcome::Completed, InputOrigin::User, false))
        .await;
    assert_eq!(harness.goal().await.unwrap().tokens_used, 15);
}

#[tokio::test]
async fn turn_usage_already_counted_is_not_added_twice() {
    // 先按 Turn 累加 10 个 token，再结算。这次 Run 的总用量是 15，只补差值 5。
    let harness = Harness::new().with_goal(sample_goal()).activated().await;
    harness.after_turn_end(turn_usage(10)).await;
    assert_eq!(harness.goal().await.unwrap().tokens_used, 10);
    harness
        .inquire(input(LoopOutcome::Completed, InputOrigin::User, false))
        .await;
    assert_eq!(harness.goal().await.unwrap().tokens_used, 15);
}

#[tokio::test]
async fn the_listener_stops_and_pauses_the_goal_when_the_run_failed() {
    let harness = Harness::new().with_goal(sample_goal()).await;
    let decided = harness
        .inquire(input(LoopOutcome::Failed, InputOrigin::User, false))
        .await;
    assert_eq!(decided, RunContinuation::Stop);
    assert_eq!(harness.goal().await.unwrap().status, GoalStatus::Paused);
}

#[tokio::test]
async fn the_listener_marks_the_goal_budget_limited_and_stops_when_the_budget_is_reached() {
    let mut goal = sample_goal();
    goal.token_budget = Some(1000);
    goal.tokens_used = 990;
    let harness = Harness::new().with_goal(goal).await;
    let decided = harness
        .inquire(input(LoopOutcome::Completed, InputOrigin::User, false))
        .await;
    assert_eq!(decided, RunContinuation::Stop);
    assert_eq!(
        harness.goal().await.unwrap().status,
        GoalStatus::BudgetLimited
    );
}

#[tokio::test]
async fn a_goal_that_is_not_activated_in_this_process_is_not_continued() {
    let harness = Harness::new().with_goal(sample_goal()).await;
    let decided = harness.inquire(system_input()).await;
    assert_eq!(decided, RunContinuation::Stop);
    assert_eq!(harness.goal().await.unwrap().status, GoalStatus::Active);
}

#[tokio::test]
async fn a_goal_overwritten_while_the_decision_was_being_made_is_not_continued() {
    // 决定要暂停目标，但写入之前目标已被别人改过：本次变更没有生效，监听器返回 Stop，
    // 下一次续推询问按新的目标状态重新判断（设计 5.4.3 节）。
    let meta = support::FakeSessionMeta::new();
    let harness = Harness::new()
        .with_goal(sample_goal())
        .with_meta(meta.clone())
        .await;
    let mut overwritten = sample_goal();
    overwritten.revision = 7;
    meta.overwrite_on_next_write(serde_json::to_value(&overwritten).expect("a goal serializes"));
    let decided = harness
        .inquire(input(LoopOutcome::Failed, InputOrigin::User, false))
        .await;
    assert_eq!(decided, RunContinuation::Stop);
}

/// 一个进行中、没有预算的目标：用量再大也不会因为预算而写入或停下，写入只由阈值决定。
fn unbudgeted_goal() -> Goal {
    let mut goal = sample_goal();
    goal.token_budget = None;
    goal
}

#[tokio::test]
async fn the_turn_accounting_adds_turn_usage_and_persists_it_at_the_threshold() {
    let meta = support::FakeSessionMeta::new();
    let harness = Harness::new()
        .with_goal(unbudgeted_goal())
        .with_meta(meta.clone())
        .await;
    harness.after_turn_end(turn_usage(500)).await;
    assert_eq!(harness.goal().await.unwrap().tokens_used, 500);
    assert_eq!(
        meta.writes(),
        0,
        "usage below the write threshold is not persisted"
    );
    harness.after_turn_end(turn_usage(1600)).await;
    assert_eq!(
        meta.writes(),
        1,
        "usage reaching the write threshold is persisted once"
    );
    assert_eq!(harness.goal().await.unwrap().tokens_used, 2100);
}

#[tokio::test]
async fn usage_is_written_once_per_threshold_not_once_per_turn_above_it() {
    // 新增量在写入之后清零，重新从 0 累加：第二段 1500 个 token 还没有再次达到阈值。
    let meta = support::FakeSessionMeta::new();
    let harness = Harness::new()
        .with_goal(unbudgeted_goal())
        .with_meta(meta.clone())
        .await;
    harness.after_turn_end(turn_usage(3000)).await;
    assert_eq!(meta.writes(), 1);
    harness.after_turn_end(turn_usage(1500)).await;
    assert_eq!(
        meta.writes(),
        1,
        "the unwritten usage starts again from zero"
    );
    harness.after_turn_end(turn_usage(21000)).await;
    assert_eq!(meta.writes(), 2);
    assert_eq!(harness.goal().await.unwrap().tokens_used, 25_500);
}

#[tokio::test]
async fn reaching_the_budget_in_a_turn_marks_the_goal_and_sets_a_loop_notice() {
    let mut goal = sample_goal();
    goal.token_budget = Some(1000);
    let harness = Harness::new().with_goal(goal).await;
    let notice = harness.after_turn_end(turn_usage(1200)).await;
    assert_eq!(
        harness.goal().await.unwrap().status,
        GoalStatus::BudgetLimited
    );
    assert_eq!(notice.as_deref(), Some(BUDGET_NOTICE));
}

#[tokio::test]
async fn usage_reconciled_at_settlement_that_reaches_the_budget_stops_the_goal() {
    // 这 15 个 token 没有按 Turn 累加过，是在结算时补上的；补上之后预算触顶。
    let mut goal = sample_goal();
    goal.token_budget = Some(1000);
    goal.tokens_used = 990;
    let harness = Harness::new().with_goal(goal).activated().await;
    let decided = harness
        .inquire(input(LoopOutcome::Completed, InputOrigin::User, false))
        .await;
    assert_eq!(
        decided,
        RunContinuation::Stop,
        "a reached budget never continues"
    );
    assert_eq!(
        harness.goal().await.unwrap().status,
        GoalStatus::BudgetLimited
    );
}

#[tokio::test]
async fn a_goal_overwritten_before_the_continuation_is_written_is_not_continued() {
    // 结论是续推，但写入之前目标已被别人改过（版本号不同）：不续推（设计 5.4.3 节）。
    let meta = support::FakeSessionMeta::new();
    let harness = Harness::new()
        .with_goal(sample_goal())
        .with_meta(meta.clone())
        .activated()
        .await;
    let mut overwritten = sample_goal();
    overwritten.revision = 7;
    meta.overwrite_on_next_write(serde_json::to_value(&overwritten).expect("a goal serializes"));
    let decided = harness
        .inquire(input(LoopOutcome::Completed, InputOrigin::User, false))
        .await;
    assert_eq!(
        decided,
        RunContinuation::Stop,
        "a continuation must not start from a goal that was changed meanwhile"
    );
}

#[tokio::test]
async fn a_continuation_counts_the_idle_round_and_a_round_with_tools_resets_it() {
    // 连续空转的轮数只在进程内保留，由每次续推更新。
    let mut idle = input(LoopOutcome::Completed, InputOrigin::User, false);
    idle.report.usage.tool_calls = 0;
    let harness = Harness::new().with_goal(sample_goal()).activated().await;
    assert!(matches!(
        harness.inquire(idle.clone()).await,
        RunContinuation::Continue { .. }
    ));
    assert_eq!(harness.goal().await.unwrap().idle_rounds, 1);
    assert!(matches!(
        harness.inquire(idle.clone()).await,
        RunContinuation::Continue { .. }
    ));
    assert_eq!(harness.goal().await.unwrap().idle_rounds, 2);
    // 第三轮仍然没有工具调用：连续空转达到上限，目标暂停。
    assert_eq!(harness.inquire(idle).await, RunContinuation::Stop);
    assert_eq!(harness.goal().await.unwrap().status, GoalStatus::Paused);
}

#[tokio::test]
async fn the_turn_accounting_passes_the_event_on_to_downstream_listeners() {
    // 生命周期事件是 waterfall：核算之后下游监听器必须照常收到事件，并能改写载荷。
    let harness = Harness::new().with_goal(sample_goal()).await;
    harness
        .context()
        .on(Listener::<LoopLifecycleWaterfall>::around(
            |_, hook, _next| {
                Box::pin(async move {
                    let mut payload = hook.payload;
                    payload
                        .extras
                        .insert("downstream".to_owned(), "saw it".to_owned());
                    Ok(payload)
                })
            },
        ))
        .expect("the downstream listener is registered");
    let payload = harness.publish_after_turn_end(turn_usage(10)).await;
    assert_eq!(
        payload.extras.get("downstream").map(String::as_str),
        Some("saw it"),
        "the event reaches the listeners registered after the accounting"
    );
    assert_eq!(harness.goal().await.unwrap().tokens_used, 10);
}
