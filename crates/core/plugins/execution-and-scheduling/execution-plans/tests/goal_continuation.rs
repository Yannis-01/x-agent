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
use codeagent_plugin_execution_plans::goal::accounting::USAGE_WRITE_THRESHOLD;
use codeagent_plugin_execution_plans::goal::continuation::{
    BUDGET_NOTICE, Decision, KIND_CONTINUATION, decide, decide_with_completion, split_run_usage,
};
use codeagent_plugin_execution_plans::goal::evaluation::{GoalEvaluator, ModelGoalEvaluator};
use codeagent_plugin_execution_plans::goal::service::{GoalError, GoalService, SetOutcome};
use codeagent_plugin_execution_plans::goal::state::{Goal, GoalAction, GoalStatus};
use codeagent_plugin_execution_plans::goal::store::StoreError;
use context_management_contracts::transcript::transcript::GoalLatestEvaluation;
use cordis_plugin_sdk::Listener;
use core_contracts::ModelRole;
use serde_json::Value;
use std::sync::Arc;
use std::sync::Mutex;
use support::Harness;
use support::{input, sample_goal, sample_goal_with_status};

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
fn step_8_a_goal_declared_complete_in_this_run_needs_an_evaluation() {
    // 模型在本轮声明了完成，目标在等待评估：判断表本身不决定续推还是停下，交给评估器。
    assert_eq!(
        decide_with_completion(
            &input(LoopOutcome::Completed, InputOrigin::User, false),
            Some(with_status(sample_goal(), GoalStatus::Complete)),
            true,
            true
        ),
        Decision::NeedsEvaluation
    );
}

#[test]
fn a_complete_goal_without_a_declaration_in_this_run_is_inert() {
    // 历史目标已经是 complete：后续普通 Run 不评估、不续推，也不因中断、失败或停止改成暂停。
    for outcome in [
        LoopOutcome::Completed,
        LoopOutcome::Failed,
        LoopOutcome::Stopped,
        LoopOutcome::Interrupted,
    ] {
        let mut input = input(outcome.clone(), InputOrigin::User, false);
        input.abort_requested = true;
        assert_eq!(
            decide_with_completion(
                &input,
                Some(with_status(sample_goal(), GoalStatus::Complete)),
                true,
                false
            ),
            Decision::Stop { goal: None },
            "{outcome:?}"
        );
    }
    let cancelled = input(LoopOutcome::Completed, InputOrigin::User, true);
    assert_eq!(
        decide_with_completion(
            &cancelled,
            Some(with_status(sample_goal(), GoalStatus::Complete)),
            true,
            false
        ),
        Decision::Stop { goal: None }
    );
}

#[test]
fn a_complete_goal_is_not_evaluated_before_the_earlier_steps_allow_it() {
    // 判断表的顺序是固定的：前面的步骤先得出结论。模型声明了完成，但这次 Run 被中断、没有正常
    // 结束，或者本进程没有激活过这个目标时，不评估，目标按前面步骤的结论处理。
    let complete = || Some(with_status(sample_goal(), GoalStatus::Complete));
    // 4. 询问期间用户按了中断：目标转为暂停。
    let Decision::Stop { goal: Some(goal) } = decide_with_completion(
        &input(LoopOutcome::Completed, InputOrigin::User, true),
        complete(),
        true,
        true,
    ) else {
        panic!("an interrupted inquiry is not evaluated");
    };
    assert_eq!(goal.status, GoalStatus::Paused);
    // 5. 这次 Run 结束前收到过中止请求。
    let mut aborted = input(LoopOutcome::Completed, InputOrigin::User, false);
    aborted.abort_requested = true;
    assert!(matches!(
        decide_with_completion(&aborted, complete(), true, true),
        Decision::Stop { goal: Some(goal) } if goal.status == GoalStatus::Paused
    ));
    // 6. 这次 Run 没有正常结束：被用户中断的 Run 不评估（设计 7.2.1 节）。
    for outcome in [
        LoopOutcome::Failed,
        LoopOutcome::Stopped,
        LoopOutcome::Interrupted,
    ] {
        assert!(
            matches!(
                decide_with_completion(
                    &input(outcome.clone(), InputOrigin::User, false),
                    complete(),
                    true,
                    true,
                ),
                Decision::Stop { goal: Some(goal) } if goal.status == GoalStatus::Paused
            ),
            "{outcome:?}"
        );
    }
    // 3. 重启后的保护：插件生成的输入不能自己激活目标。
    assert_eq!(
        decide_with_completion(&system_input(), complete(), false, true),
        Decision::Stop { goal: None }
    );
    // 1. 子代理会话不改动目标。
    assert_eq!(
        decide_with_completion(&subagent_input(), complete(), true, true),
        Decision::Stop { goal: None }
    );
}

#[test]
fn a_goal_that_is_not_complete_is_never_evaluated() {
    // 模型没有声明完成时不调用评估器：进行中的目标续推，其余状态不续推。预算和空转的判断在
    // “需要评估”之后，所以这里的目标无论预算多少都不需要评估。
    let mut over_budget = sample_goal();
    over_budget.tokens_used = 1_000;
    assert!(matches!(
        decide(
            &input(LoopOutcome::Completed, InputOrigin::User, false),
            Some(over_budget),
            true
        ),
        Decision::Stop { .. }
    ));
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
// 一次 Run 的用量分属两个目标
// ---------------------------------------------------------------------------

#[test]
fn the_usage_of_a_run_that_belongs_entirely_to_the_current_goal_is_not_split() {
    // 目标在这次 Run 期间没有被替换：按 Turn 累加的记录不超过目标自己的已用 token。判断所依据的
    // “这次 Run 之前的用量”就是目标原有的用量，这次 Run 的用量就是报告里的总用量。
    assert_eq!(split_run_usage(990, 10, 15), (980, 15));
    // 询问之前没有任何按 Turn 的累加。
    assert_eq!(split_run_usage(0, 0, 15), (0, 15));
    // 询问之前已经全部累加过。
    assert_eq!(split_run_usage(15, 15, 15), (0, 15));
}

#[test]
fn the_usage_recorded_on_a_replaced_goal_is_left_out_of_the_current_goals_share() {
    // Run 进行到一半时目标被替换：这次 Run 一共累加了 25 个 token（旧目标 20，新目标 5），当前
    // 目标自己的已用 token 只有 5。报告里的总用量也是 25，没有尚未累加的部分。
    assert_eq!(split_run_usage(5, 25, 25), (0, 5));
    // 记录不超过目标自己的已用 token：没有用量记在被替换的目标上，目标原有的用量不属于这次
    // Run。（被替换后写入的目标从 0 开始，它的已用 token 都来自这次 Run，所以“目标在这次 Run
    // 之前用过 token”与“记录里有被替换目标的用量”不会同时出现。）
    assert_eq!(split_run_usage(35, 25, 25), (10, 25));
    // 报告的总用量比累加的还多：多出来的部分发生在询问之前，属于当前目标。
    assert_eq!(split_run_usage(5, 25, 28), (0, 8));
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

/// 同一个 Run 内模型先声明完成、后做首次用量核算时，完成声明不能被“切换 Run”误清掉。
///
/// 真实 Runtime 的顺序是：工具调用 `update_goal(complete)` 写入完成声明，随后 Turn 结束时的
/// 用量核算才第一次看见这个 Run。这个顺序必须让续推判断进入评估，而不是把 complete 当成
/// 没有声明的历史目标静默停止。
#[tokio::test]
async fn first_usage_accounting_for_a_run_keeps_its_completion_declaration() {
    let evaluator = FakeEvaluator::returning(Evaluation {
        verdict: Verdict::Satisfied,
        reason: "评估通过".into(),
    });
    let harness = Harness::new()
        .with_goal(complete_goal())
        .with_completion_declared_in_run()
        .with_evaluator(Arc::new(evaluator.clone()))
        .activated()
        .await;

    // 与真实 Runtime 相同：完成声明先写入内存，随后这个 Run 的第一次用量核算才到达。
    harness.after_turn_end(turn_usage(10)).await;
    let decided = harness
        .inquire(input(LoopOutcome::Completed, InputOrigin::User, false))
        .await;

    assert_eq!(decided, RunContinuation::Stop);
    assert_eq!(evaluator.calls(), 1, "the completion declaration must still be evaluated");
    let goal = harness.goal().await.unwrap();
    assert_eq!(goal.status, GoalStatus::Complete);
    assert_eq!(goal.turns_evaluated, 1);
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

// --- 重启后的激活（设计 5.6.2 节）---------------------------------------------------------
//
// 进程重启后目标不自动续推。两种情况把目标标记为已激活：用户在这个进程里创建、确认替换或恢复
// 目标；以及用户的下一条输入触发的 Run 结算时。下面三个用例的基座都不带 `.activated()`，表示
// 进程重启之后。

#[tokio::test]
async fn a_user_input_after_a_restart_activates_the_goal_so_the_next_continuation_goes_on() {
    // 用户重启后直接发一条消息：它触发的 Run 结算时目标被标记为已激活，所以这次询问续推；续推
    // 出来的 Run 是系统来源的，它结算时仍然续推。
    let harness = Harness::new()
        .with_goal(sample_goal())
        .clock_starts_at(1_000_000_000_000)
        .await;
    assert!(
        matches!(
            harness
                .inquire(input(LoopOutcome::Completed, InputOrigin::User, false))
                .await,
            RunContinuation::Continue { .. }
        ),
        "the run started by the user's input continues the goal"
    );
    assert!(
        matches!(
            harness.inquire(system_input()).await,
            RunContinuation::Continue { .. }
        ),
        "the continuation run is system-sourced and still continues: the goal was activated"
    );
}

#[tokio::test]
async fn without_activation_a_system_input_still_stops_after_a_restart() {
    // 重启保护本身不变：本进程没有激活过目标时，系统来源的询问仍然停下。
    let harness = Harness::new()
        .with_goal(sample_goal())
        .clock_starts_at(1_000_000_000_000)
        .await;
    assert_eq!(harness.inquire(system_input()).await, RunContinuation::Stop);
    assert_eq!(harness.goal().await.unwrap().status, GoalStatus::Active);
}

#[tokio::test]
async fn a_user_input_in_a_session_without_a_goal_leaves_nothing_activated() {
    // 会话里没有目标：用户来源的询问不留下激活标记。标记在进程内表里新建一条记录，没有目标的
    // 会话不需要它。
    let harness = Harness::new().await;
    assert_eq!(
        harness
            .inquire(input(LoopOutcome::Completed, InputOrigin::User, false))
            .await,
        RunContinuation::Stop
    );
    assert!(!harness.service().is_activated(&"s".into()));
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

// --- 用量核算的写入与用户操作同时发生（设计 5.4.3 节）---------------------------------
//
// 用量核算先读一次目标做预算判断，达到写入条件时为了写入再读一次。两次读取之间用户可能改了
// 目标（Run 正在执行，用户随时可以暂停它）。写入必须以第二次读到的目标为准，不能把用户刚写入
// 的状态改回去。

/// 在 `meta` 上挂一个钩子：用量核算为写入而第二次读目标之前，用户执行一次 `pause`。返回共享的
/// 单元格，里面是那次 `pause` 的结果。
///
/// 钩子是同步的，而 `pause` 是异步的：把它交给运行时的另一个线程执行，当前线程等它结束。所以
/// 用到它的用例运行在多线程运行时上。
fn pause_before_next_goal_read(
    meta: &support::FakeSessionMeta,
    service: Arc<GoalService>,
) -> Arc<Mutex<Option<Result<Goal, GoalError>>>> {
    let paused = Arc::new(Mutex::new(None));
    let outcome = Arc::clone(&paused);
    // 用量核算先读一次目标判断预算，达到写入条件时再读一次。这两次读取之前，Turn 核算还会先读
    // 一次目标确认会话里有目标（见 `GoalTurnAccounting::account`），所以要跳过前两次读取，才让
    // 用户的暂停落在核算的两次读取之间。跳过的次数写少了，暂停就落在核算的第一次读取之前，
    // 那时读到的是已经暂停的目标，被测的写入分支不会被走到。
    meta.before_next_read_of(
        "goal",
        "thread_goal",
        2,
        Arc::new(move || {
            let service = Arc::clone(&service);
            let (sent, done) = std::sync::mpsc::channel();
            tokio::spawn(async move {
                let result = service.pause(&"s".into()).await;
                // 通道的另一端可能已经不在等了（用例提前失败），发送失败不影响结果。
                let _ = sent.send(result);
            });
            match done.recv() {
                Ok(result) => {
                    *outcome.lock().expect("the pause outcome is writable") = Some(result)
                }
                Err(_) => panic!("the paused task did not report its outcome"),
            }
        }),
    );
    paused
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_pause_written_while_the_usage_is_accounted_is_not_undone_by_a_reached_budget() {
    // 预算触顶让这次核算立即写入。写入之前目标已经被用户暂停：状态保持暂停，只加上用量。
    let mut goal = sample_goal();
    goal.tokens_used = 900;
    let meta = support::FakeSessionMeta::new();
    let harness = Harness::new().with_goal(goal).with_meta(meta.clone()).await;
    let paused = pause_before_next_goal_read(&meta, harness.service());

    harness.after_turn_end(turn_usage(200)).await;

    let goal = harness.goal().await.unwrap();
    assert_eq!(goal.status, GoalStatus::Paused);
    assert_eq!(goal.tokens_used, 1_100);
    assert!(
        matches!(
            paused
                .lock()
                .expect("the pause outcome is readable")
                .as_ref(),
            Some(Ok(_))
        ),
        "the user's pause succeeds"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_pause_written_while_the_usage_is_accounted_is_not_undone_by_a_write_at_the_threshold() {
    // 没有触顶，只是新增用量达到写入阈值：写入同样以重新读到的目标为准。
    let meta = support::FakeSessionMeta::new();
    let harness = Harness::new()
        .with_goal(unbudgeted_goal())
        .with_meta(meta.clone())
        .await;
    let paused = pause_before_next_goal_read(&meta, harness.service());

    harness
        .after_turn_end(turn_usage(USAGE_WRITE_THRESHOLD))
        .await;

    let goal = harness.goal().await.unwrap();
    assert_eq!(goal.status, GoalStatus::Paused);
    assert_eq!(goal.tokens_used, USAGE_WRITE_THRESHOLD);
    assert!(
        matches!(
            paused
                .lock()
                .expect("the pause outcome is readable")
                .as_ref(),
            Some(Ok(_))
        ),
        "the user's pause succeeds"
    );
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

/// 一次没有任何工具调用、正常结束的 Run。
fn idle_input() -> RunContinuationInput {
    let mut idle = input(LoopOutcome::Completed, InputOrigin::User, false);
    idle.report.usage.tool_calls = 0;
    idle
}

#[tokio::test]
async fn resuming_a_goal_starts_the_idle_count_again() {
    // 设计 7.5.2 节：用户恢复目标时，连续空转的轮数清零。
    let harness = Harness::new().with_goal(sample_goal()).activated().await;
    assert!(matches!(
        harness.inquire(idle_input()).await,
        RunContinuation::Continue { .. }
    ));
    assert!(matches!(
        harness.inquire(idle_input()).await,
        RunContinuation::Continue { .. }
    ));
    assert_eq!(harness.goal().await.unwrap().idle_rounds, 2);

    harness.service().pause(&"s".into()).await.unwrap();
    harness.service().resume(&"s".into()).await.unwrap();

    // 如果计数没有清零，这一轮就是连续第三轮空转，目标会被熔断暂停。
    assert!(
        matches!(
            harness.inquire(idle_input()).await,
            RunContinuation::Continue { .. }
        ),
        "an idle round after the user resumes the goal continues instead of tripping the breaker"
    );
    let goal = harness.goal().await.unwrap();
    assert_eq!(goal.status, GoalStatus::Active);
    assert_eq!(goal.idle_rounds, 1, "the count starts again from zero");
}

#[tokio::test]
async fn resubmitting_the_same_goal_starts_the_idle_count_again() {
    // 目标被用户修改（这里重新提交同一个目标）时，连续空转的轮数同样清零。
    let harness = Harness::new().with_goal(sample_goal()).activated().await;
    for _ in 0..2 {
        assert!(matches!(
            harness.inquire(idle_input()).await,
            RunContinuation::Continue { .. }
        ));
    }
    assert_eq!(harness.goal().await.unwrap().idle_rounds, 2);

    harness.service().pause(&"s".into()).await.unwrap();
    let SetOutcome::Updated(updated) = harness
        .service()
        .set(
            &"s".into(),
            sample_goal().objective.as_str(),
            Some(5_000),
            false,
        )
        .await
        .unwrap()
    else {
        panic!("re-submitting the same objective updates the goal");
    };
    assert_eq!(updated.status, GoalStatus::Active);
    assert_eq!(
        updated.idle_rounds, 0,
        "the returned goal carries the count that starts again"
    );
    assert_eq!(
        harness.goal().await.unwrap().idle_rounds,
        0,
        "the count read back starts again"
    );
}

// ---------------------------------------------------------------------------
// 新建或替换目标时，旧目标的进程内状态不带到新目标上
// ---------------------------------------------------------------------------

/// 请求替换预置的目标，紧接着确认替换。返回替换后的目标。
///
/// 需要在“发出请求”和“确认”之间做别的事情的测试，自己分两步调用 `set`。
async fn replace_goal(harness: &Harness) -> Goal {
    harness
        .service()
        .set(&"s".into(), "新目标", None, false)
        .await
        .unwrap();
    let SetOutcome::Replaced(replaced) = harness
        .service()
        .set(&"s".into(), "新目标", None, true)
        .await
        .unwrap()
    else {
        panic!("a confirmed request replaces the goal");
    };
    replaced
}

#[tokio::test]
async fn a_replaced_goal_does_not_inherit_the_unwritten_usage_of_the_old_one() {
    // 旧目标有尚未写入的用量（100 个 token 低于写入阈值）。替换之后这些用量不属于新目标。
    let harness = Harness::new().with_goal(sample_goal()).await;
    harness.after_turn_end_for(turn_usage(100), 30).await;
    let before = harness.goal().await.unwrap();
    assert_eq!(before.tokens_used, 100);
    assert_eq!(before.time_used_seconds, 30);

    let replaced = replace_goal(&harness).await;
    assert_eq!(replaced.tokens_used, 0);
    assert_eq!(replaced.time_used_seconds, 0);
    let goal = harness.goal().await.unwrap();
    assert_eq!(
        goal.tokens_used, 0,
        "the usage of the old goal is not added to the new one"
    );
    assert_eq!(goal.time_used_seconds, 0);
}

#[tokio::test]
async fn a_replaced_goal_only_counts_the_time_since_the_replacement() {
    // 旧目标上一次核算是 500 秒之前。新目标的时长从替换的那一刻起算，不包含这 500 秒。
    let harness = Harness::new().with_goal(sample_goal()).await;
    harness.after_turn_end_for(turn_usage(100), 30).await;
    // 发出替换请求，500 秒之后才确认：新目标的时长从确认（写入新目标）的那一刻起算。
    harness
        .service()
        .set(&"s".into(), "新目标", None, false)
        .await
        .unwrap();
    harness.advance_clock(500);
    let SetOutcome::Replaced(replaced) = harness
        .service()
        .set(&"s".into(), "新目标", None, true)
        .await
        .unwrap()
    else {
        panic!("a confirmed request replaces the goal");
    };
    assert_eq!(replaced.created_at, 530_000);

    harness.after_turn_end_for(turn_usage(10), 40).await;
    let goal = harness.goal().await.unwrap();
    assert_eq!(
        goal.time_used_seconds, 40,
        "only the time after the replacement is counted"
    );
    assert_eq!(goal.tokens_used, 10);
}

#[tokio::test]
async fn a_replaced_goal_does_not_inherit_the_pause_of_the_old_one() {
    // 旧目标处于暂停时被替换。新目标在进行中，它的时长不扣除旧目标暂停的那段时间。
    let harness = Harness::new().with_goal(sample_goal()).await;
    harness.after_turn_end_for(turn_usage(100), 30).await;
    // 暂停之前旧目标又运行了 20 秒，这一段还没有核算过。它不属于后面的暂停：如果替换时只
    // 结束了暂停、没有把核算起点移到现在，新目标的时长会把这 20 秒也算进去。
    harness.advance_clock(20);
    harness.service().pause(&"s".into()).await.unwrap();
    harness
        .service()
        .set(&"s".into(), "新目标", None, false)
        .await
        .unwrap();
    harness.advance_clock(600);
    let replaced = replace_goal(&harness).await;
    assert_eq!(replaced.status, GoalStatus::Active);

    // 旧目标暂停了 600 秒，之后新目标运行了 40 秒：新目标的已用时长是 40 秒。
    harness.after_turn_end_for(turn_usage(10), 40).await;
    let goal = harness.goal().await.unwrap();
    assert_eq!(
        goal.time_used_seconds, 40,
        "neither the old goal's pause nor its running time is carried over"
    );
    assert_eq!(goal.tokens_used, 10);
}

#[tokio::test]
async fn a_created_goal_does_not_inherit_the_state_of_the_completed_one_before_it() {
    // 上一个目标已完成，接着新建一个：新目标的用量和时长都从零开始，时长从创建的时刻起算。
    let harness = Harness::new()
        .with_goal(sample_goal_with_status(GoalStatus::Complete))
        .await;
    // 已完成的目标仍然累加用量：这些 token 是为它用掉的。
    harness.after_turn_end_for(turn_usage(100), 30).await;
    harness.advance_clock(200);
    let SetOutcome::Created(created) = harness
        .service()
        .set(&"s".into(), "下一个目标", None, false)
        .await
        .unwrap()
    else {
        panic!("setting a goal after a completed one creates a new one");
    };
    assert_eq!(created.created_at, 230_000);

    let goal = harness.goal().await.unwrap();
    assert_eq!(goal.tokens_used, 0);
    assert_eq!(goal.time_used_seconds, 0);
    harness.after_turn_end_for(turn_usage(5), 25).await;
    let goal = harness.goal().await.unwrap();
    assert_eq!(goal.time_used_seconds, 25);
    assert_eq!(goal.tokens_used, 5);
}

#[tokio::test]
async fn the_first_goal_of_a_session_counts_time_from_its_creation() {
    // 业务接口运行了一段时间之后才创建目标：目标的时长从创建的时刻起算，不包含创建之前的时间。
    let harness = Harness::new().await;
    harness.advance_clock(7_000);
    harness
        .service()
        .set(&"s".into(), "迁移到 Y", None, false)
        .await
        .unwrap();
    harness.after_turn_end_for(turn_usage(5), 25).await;
    assert_eq!(
        harness.goal().await.unwrap().time_used_seconds,
        25,
        "the time before the goal existed is not counted"
    );
}

#[tokio::test]
async fn a_goal_loaded_from_the_metadata_counts_time_from_when_the_service_started() {
    // 目标在业务接口启动之前就已经存在（例如进程重启后从元数据里读出来的目标）：时钟已经
    // 走到了很远的地方。它此前的用量已经记在元数据里；之后的时长从业务接口启动的那一刻
    // 起算，启动之前经过的时间不计入。
    let harness = Harness::new()
        .with_goal(sample_goal())
        .clock_starts_at(1_000_000_000_000)
        .await;
    harness.after_turn_end_for(turn_usage(5), 25).await;
    let goal = harness.goal().await.unwrap();
    assert_eq!(
        goal.time_used_seconds, 25,
        "only the time in this process is counted"
    );
    assert_eq!(goal.tokens_used, 5);
}

#[tokio::test]
async fn replacing_a_goal_keeps_the_mark_that_it_was_activated_in_this_process() {
    // “本进程激活过这个目标”的标记属于会话：替换之后保留，新的目标不因重启后的保护而停下。
    let harness = Harness::new().with_goal(sample_goal()).activated().await;
    replace_goal(&harness).await;
    assert!(harness.service().is_activated(&"s".into()));
}

#[tokio::test]
async fn a_run_that_started_before_the_goal_was_replaced_does_not_add_its_earlier_usage_to_the_new_goal()
 {
    // 一次 Run 进行到一半时目标被替换：这次 Run 前半段的用量记在旧目标上，随旧目标一起作废。
    // 这次 Run 结算时，不能把“整次 Run 的总用量”与“新目标已经累加的量”之间的差额补到新目标
    // 上，否则旧目标消耗的用量会被算到新目标上。
    let harness = Harness::new().with_goal(sample_goal()).activated().await;
    // 前半段：两个 Turn，各 10 个 token，记在旧目标上。
    harness.after_turn_end(turn_usage(10)).await;
    harness.after_turn_end(turn_usage(10)).await;
    replace_goal(&harness).await;
    // 后半段：一个 Turn，5 个 token，记在新目标上。
    harness.after_turn_end(turn_usage(5)).await;
    assert_eq!(harness.goal().await.unwrap().tokens_used, 5);

    // 这次 Run 结算。报告里的总用量是 25 个 token（前半段 20，后半段 5）。
    let mut report = input(LoopOutcome::Completed, InputOrigin::User, false);
    report.report.usage.prompt_tokens = 25;
    report.report.usage.completion_tokens = 0;
    harness.inquire(report).await;
    assert_eq!(
        harness.goal().await.unwrap().tokens_used,
        5,
        "only the usage since the replacement belongs to the new goal"
    );
}

/// 一次 Run 进行到一半时目标被替换：前半段两个 Turn 各 10 个 token 记在旧目标上，替换之后一个
/// Turn 用了 5 个 token，记在新目标上。新目标的预算是 `budget`。返回替换后的目标。
///
/// 之后这次 Run 结算时，报告里的总用量是 25 个 token（前半段 20，后半段 5）。
async fn replace_the_goal_mid_run(harness: &Harness, budget: Option<u64>) -> Goal {
    harness.after_turn_end(turn_usage(10)).await;
    harness.after_turn_end(turn_usage(10)).await;
    harness
        .service()
        .set(&"s".into(), "新目标", budget, false)
        .await
        .unwrap();
    let SetOutcome::Replaced(replaced) = harness
        .service()
        .set(&"s".into(), "新目标", budget, true)
        .await
        .unwrap()
    else {
        panic!("a confirmed request replaces the goal");
    };
    harness.after_turn_end(turn_usage(5)).await;
    replaced
}

/// 这次 Run 结算时的询问：报告里的总用量是 `tokens` 个 token。
fn run_report(tokens: u64) -> RunContinuationInput {
    let mut report = input(LoopOutcome::Completed, InputOrigin::User, false);
    report.report.usage.prompt_tokens = tokens;
    report.report.usage.completion_tokens = 0;
    report
}

#[tokio::test]
async fn a_goal_replaced_mid_run_is_judged_on_its_own_share_of_the_runs_usage() {
    // 同一次 Run 的用量分属两个目标。判断预算时只算新目标自己的那部分（5），不算旧目标的（20）：
    // 否则新目标会在自己的用量还很少时，因为旧目标的用量而触顶。
    let harness = Harness::new().with_goal(sample_goal()).activated().await;
    let replaced = replace_the_goal_mid_run(&harness, Some(10)).await;
    assert_eq!(replaced.token_budget, Some(10));

    let decided = harness.inquire(run_report(25)).await;
    let RunContinuation::Continue { prompt, .. } = decided else {
        panic!("the new goal used 5 of its 10 tokens and continues");
    };
    // 续推消息里的已用 token 和剩余额度同样只算新目标自己的部分。
    assert!(prompt.text.contains("已用 token：5"), "{}", prompt.text);
    assert!(prompt.text.contains("剩余 token：5"), "{}", prompt.text);
    let goal = harness.goal().await.unwrap();
    assert_eq!(goal.status, GoalStatus::Active);
    assert_eq!(goal.tokens_used, 5);
}

#[tokio::test]
async fn a_continuation_after_a_mid_run_replacement_reports_only_the_new_goals_usage() {
    let harness = Harness::new().with_goal(sample_goal()).activated().await;
    replace_the_goal_mid_run(&harness, None).await;

    let RunContinuation::Continue { prompt, .. } = harness.inquire(run_report(25)).await else {
        panic!("a goal without a budget continues");
    };
    assert!(prompt.text.contains("已用 token：5"), "{}", prompt.text);
    assert!(
        !prompt.text.contains("已用 token：25"),
        "the usage of the replaced goal is not reported: {}",
        prompt.text
    );
}

#[tokio::test]
async fn usage_already_counted_per_turn_is_judged_once() {
    // 按 Turn 累加过的用量已经在目标的已用 token 里：判断时只补上报告里多出来的部分，不重复计入。
    // 目标原有 980 个 token，累加 10 个之后是 990；报告的总用量是 15，判断依据是 990 + 5 = 995，
    // 没有到 1000 的预算。
    let mut goal = sample_goal();
    goal.tokens_used = 980;
    let harness = Harness::new().with_goal(goal).activated().await;
    harness.after_turn_end(turn_usage(10)).await;

    let decided = harness
        .inquire(input(LoopOutcome::Completed, InputOrigin::User, false))
        .await;
    assert!(
        matches!(decided, RunContinuation::Continue { .. }),
        "usage that has already been counted is not added to the goal a second time"
    );
    let goal = harness.goal().await.unwrap();
    assert_eq!(goal.tokens_used, 995);
    assert_eq!(goal.status, GoalStatus::Active);
}

#[tokio::test]
async fn a_replacement_whose_write_fails_keeps_the_old_goal_state() {
    // 只有新目标确实写入之后才重置进程内状态。写入新目标失败时（这里模拟被别人覆盖），旧目标
    // 保持不变，它尚未写入的用量也还在。
    let meta = support::FakeSessionMeta::new();
    let harness = Harness::new()
        .with_goal(sample_goal())
        .with_meta(meta.clone())
        .await;
    harness.after_turn_end_for(turn_usage(100), 30).await;
    harness
        .service()
        .set(&"s".into(), "新目标", None, false)
        .await
        .unwrap();
    // 写入新目标之后，存储里的目标被换成另一个版本：写入方重读时发现被覆盖。
    let mut kept = sample_goal();
    kept.revision = 7;
    meta.overwrite_on_next_write(serde_json::to_value(&kept).expect("a goal serializes"));
    assert!(matches!(
        harness
            .service()
            .set(&"s".into(), "新目标", None, true)
            .await
            .unwrap_err(),
        GoalError::Store(StoreError::Overwritten)
    ));
    let goal = harness.goal().await.unwrap();
    assert_eq!(goal.objective, "迁移到 Y");
    assert_eq!(
        goal.revision, 7,
        "the stored goal is the one that overwrote the write"
    );
    assert_eq!(goal.tokens_used, 100, "the old goal keeps its usage");
    assert_eq!(goal.time_used_seconds, 30);
}

#[tokio::test]
async fn raising_the_budget_of_a_budget_limited_goal_starts_the_idle_count_again() {
    // 预算触顶让目标停下时，计数留在原处；提高预算让目标回到进行中，计数从零开始。
    let mut goal = sample_goal();
    goal.token_budget = None;
    let harness = Harness::new().with_goal(goal).activated().await;
    for _ in 0..2 {
        assert!(matches!(
            harness.inquire(idle_input()).await,
            RunContinuation::Continue { .. }
        ));
    }
    assert_eq!(harness.goal().await.unwrap().idle_rounds, 2);

    // 把预算降到已用 token 以下：下一次核算发现预算触顶，目标转为 budget_limited。
    let used = harness.goal().await.unwrap().tokens_used;
    let service = harness.service();
    service.set_budget(&"s".into(), Some(used)).await.unwrap();
    assert_eq!(
        service
            .add_usage(&"s".into(), 1, 0, None)
            .await
            .unwrap()
            .unwrap()
            .status,
        GoalStatus::BudgetLimited
    );
    assert_eq!(
        service.get(&"s".into()).await.unwrap().unwrap().idle_rounds,
        2,
        "stopping for the budget does not touch the count"
    );

    let resumed = service
        .set_budget(&"s".into(), Some(used + 5_000))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(resumed.status, GoalStatus::Active);
    assert_eq!(
        resumed.idle_rounds, 0,
        "a goal that becomes active again starts the count again"
    );
}

// --- 没有目标的会话 -------------------------------------------------------------------------
//
// 用量核算先确认会话里有目标，再取时长和累加用量：没有目标的会话不留下任何核算进度。

#[tokio::test]
async fn a_session_without_a_goal_ignores_turns_until_a_goal_is_created() {
    // 目标创建之前这个会话已经有过 Turn。创建目标之后再核算一个 Turn：时长从创建的那一刻起算，
    // 不包含创建之前的时间；token 数是创建之后那一个 Turn 的用量。
    let harness = Harness::new().await;
    harness.after_turn_end_for(turn_usage(500), 700).await;
    harness.advance_clock(300);
    harness
        .service()
        .set(&"s".into(), "迁移到 Y", None, false)
        .await
        .unwrap();
    harness.after_turn_end_for(turn_usage(30), 40).await;
    let goal = harness.goal().await.unwrap();
    assert_eq!(
        goal.time_used_seconds, 40,
        "the time before the goal existed is not counted"
    );
    assert_eq!(goal.tokens_used, 30);
}

#[tokio::test]
async fn a_session_without_a_goal_writes_nothing_for_its_turns() {
    // 没有目标的会话经历两次 Turn 结束：不 panic，也不写入任何元数据。
    let meta = support::FakeSessionMeta::new();
    let harness = Harness::new().with_meta(meta.clone()).await;
    harness.after_turn_end_for(turn_usage(5_000), 60).await;
    harness.after_turn_end_for(turn_usage(5_000), 60).await;
    assert_eq!(meta.writes(), 0);
    assert!(harness.goal().await.is_none());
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

// ---------------------------------------------------------------------------
// 评估接入续推判断（设计 7.2 节）：模型声明了完成，这次 Run 正常结束时评估这次声明
// ---------------------------------------------------------------------------

use codeagent_plugin_execution_plans::goal::evaluation::{Evaluation, PauseVerdict, Verdict};
use support::{FakeEvaluator, FakeSession};

/// 一个模型已经声明完成、等待评估的目标。
fn complete_goal() -> Goal {
    with_status(sample_goal(), GoalStatus::Complete)
}

#[tokio::test]
async fn a_declared_completion_that_passes_evaluation_stays_complete_and_stops() {
    let evaluator = FakeEvaluator::returning(Evaluation {
        verdict: Verdict::Satisfied,
        reason: "都通过了".into(),
    });
    let harness = Harness::new()
        .with_goal(complete_goal())
        .with_completion_declared_in_run()
        .with_evaluator(Arc::new(evaluator))
        .activated()
        .await;
    let decided = harness
        .inquire(input(LoopOutcome::Completed, InputOrigin::User, false))
        .await;
    assert_eq!(decided, RunContinuation::Stop);
    assert_eq!(harness.goal().await.unwrap().status, GoalStatus::Complete);
}

#[tokio::test]
async fn a_declared_completion_that_is_rejected_returns_to_active_and_continues_with_the_reason() {
    let evaluator = FakeEvaluator::returning(Evaluation {
        verdict: Verdict::NotSatisfied,
        reason: "测试尚未通过".into(),
    });
    let harness = Harness::new()
        .with_goal(complete_goal())
        .with_completion_declared_in_run()
        .with_evaluator(Arc::new(evaluator))
        .activated()
        .await;
    let decided = harness
        .inquire(input(LoopOutcome::Completed, InputOrigin::User, false))
        .await;
    let RunContinuation::Continue { prompt, .. } = decided else {
        panic!("a rejected completion continues the goal");
    };
    assert!(prompt.text.contains("测试尚未通过"));
    assert_eq!(harness.goal().await.unwrap().status, GoalStatus::Active);
}

#[tokio::test]
async fn a_blocked_evaluation_pauses_the_goal() {
    let evaluator = FakeEvaluator::returning(Evaluation {
        verdict: Verdict::Blocked,
        reason: "需要用户提供凭据".into(),
    });
    let harness = Harness::new()
        .with_goal(complete_goal())
        .with_completion_declared_in_run()
        .with_evaluator(Arc::new(evaluator))
        .activated()
        .await;
    assert_eq!(
        harness
            .inquire(input(LoopOutcome::Completed, InputOrigin::User, false))
            .await,
        RunContinuation::Stop
    );
    assert_eq!(harness.goal().await.unwrap().status, GoalStatus::Paused);
}

#[tokio::test]
async fn a_failed_evaluation_continues_and_counts_toward_the_breaker() {
    let harness = Harness::new()
        .with_goal(complete_goal())
        .with_completion_declared_in_run()
        .with_evaluator(Arc::new(FakeEvaluator::failing()))
        .activated()
        .await;
    let decided = harness
        .inquire(input(LoopOutcome::Completed, InputOrigin::User, false))
        .await;
    assert!(matches!(decided, RunContinuation::Continue { .. }));
    assert_eq!(
        harness
            .goal()
            .await
            .unwrap()
            .consecutive_evaluation_failures,
        Some(1)
    );
}

#[tokio::test]
async fn the_third_consecutive_evaluation_failure_pauses_the_goal() {
    let mut goal = complete_goal();
    goal.consecutive_evaluation_failures = Some(2);
    let harness = Harness::new()
        .with_goal(goal)
        .with_completion_declared_in_run()
        .with_evaluator(Arc::new(FakeEvaluator::failing()))
        .activated()
        .await;
    assert_eq!(
        harness
            .inquire(input(LoopOutcome::Completed, InputOrigin::User, false))
            .await,
        RunContinuation::Stop
    );
    assert_eq!(harness.goal().await.unwrap().status, GoalStatus::Paused);
}

#[tokio::test]
async fn the_evaluator_is_not_called_when_the_model_did_not_declare_completion() {
    let evaluator = FakeEvaluator::counting();
    let harness = Harness::new()
        .with_goal(sample_goal())
        .with_evaluator(Arc::new(evaluator.clone()))
        .activated()
        .await;
    harness
        .inquire(input(LoopOutcome::Completed, InputOrigin::User, false))
        .await;
    assert_eq!(evaluator.calls(), 0);
}

#[tokio::test]
async fn an_interrupt_during_the_evaluation_pauses_the_goal() {
    // 询问的取消令牌在评估进行期间被取消：评估器收到 Cancelled，目标转为 paused，不续推。
    let evaluator = FakeEvaluator::hanging();
    let harness = Harness::new()
        .with_goal(complete_goal())
        .with_completion_declared_in_run()
        .with_evaluator(Arc::new(evaluator.clone()))
        .activated()
        .await;
    let decided = harness
        .inquire_and_cancel(
            input(LoopOutcome::Completed, InputOrigin::User, false),
            evaluator.wait_for_calls(1),
        )
        .await;
    assert_eq!(decided, RunContinuation::Stop);
    assert_eq!(harness.goal().await.unwrap().status, GoalStatus::Paused);
}

// ---------------------------------------------------------------------------
// 暂停验证（设计 7.3 节）：模型在这次 Run 里请求了暂停，Run 正常结束时验证这次暂停
// ---------------------------------------------------------------------------

#[tokio::test]
async fn a_pause_requested_by_the_model_is_kept_when_the_validator_allows_it() {
    // 验证器需要证据才会被调用（没有证据的暂停请求直接判为不允许），所以这里给出这次 Run 的
    // 消息。假评估器默认的暂停验证结论是“允许暂停”。
    let evaluator = FakeEvaluator::counting();
    let harness = Harness::new()
        .with_goal(with_status(sample_goal(), GoalStatus::Paused))
        .with_pause_requested_in_run("需要凭据")
        .with_evaluator(Arc::new(evaluator.clone()))
        .with_messages(support::assistant_messages(&["迁移到一半，需要凭据"]))
        .activated()
        .await;
    let decided = harness
        .inquire(input(LoopOutcome::Completed, InputOrigin::User, false))
        .await;
    assert_eq!(decided, RunContinuation::Stop);
    let goal = harness.goal().await.unwrap();
    assert_eq!(goal.status, GoalStatus::Paused);
    assert_eq!(
        goal.latest_evaluation.map(|e| e.result),
        Some("blocked".into())
    );
    assert_eq!(evaluator.pause_calls(), 1, "the validator is called");
}

#[tokio::test]
async fn a_pause_requested_by_the_model_is_undone_when_the_validator_rejects_it() {
    // 验证器认为理由不成立：目标回到进行中并续推，续推消息带上验证器给出的理由，让模型知道
    // 为什么不能暂停。
    let evaluator =
        FakeEvaluator::counting().with_pause_verdict(PauseVerdict::Continue, "还可以自主推进");
    let harness = Harness::new()
        .with_goal(with_status(sample_goal(), GoalStatus::Paused))
        .with_pause_requested_in_run("需要凭据")
        .with_evaluator(Arc::new(evaluator))
        .with_messages(support::assistant_messages(&["迁移完成了一半"]))
        .activated()
        .await;
    let decided = harness
        .inquire(input(LoopOutcome::Completed, InputOrigin::User, false))
        .await;
    let RunContinuation::Continue { prompt, .. } = decided else {
        panic!("a rejected pause resumes the goal");
    };
    assert!(prompt.text.contains("还可以自主推进"));
    assert_eq!(harness.goal().await.unwrap().status, GoalStatus::Active);
}

#[tokio::test]
async fn a_pause_rejected_by_the_validator_keeps_the_idle_count() {
    // 暂停验证驳回模型的暂停请求时，目标也从暂停回到进行中。这不是用户恢复目标，不在设计
    // 7.5.2 节的清零时机里：之前累计的空转轮继续有效。先累计两轮空转，再让模型请求一次暂停并
    // 被驳回，之后又是一轮空转：连续空转达到上限，目标停下。
    let evaluator =
        FakeEvaluator::counting().with_pause_verdict(PauseVerdict::Continue, "还可以自主推进");
    let harness = Harness::new()
        .with_goal(sample_goal())
        .with_evaluator(Arc::new(evaluator.clone()))
        .with_messages(support::assistant_messages(&["迁移完成了一半"]))
        .activated()
        .await;
    for _ in 0..2 {
        assert!(matches!(
            harness.inquire(idle_input()).await,
            RunContinuation::Continue { .. }
        ));
    }
    assert_eq!(harness.goal().await.unwrap().idle_rounds, 2);

    // 模型请求暂停，验证器驳回：目标回到进行中，连续空转仍然是 2，所以这一轮如果续推就是第三轮。
    let revision = harness.goal().await.unwrap().revision;
    harness
        .service()
        .mark_model_update(
            &"s".into(),
            revision,
            GoalAction::RequestPause {
                reason: "需要凭据".into(),
            },
        )
        .await
        .expect("the model requests a pause");
    let decided = harness.inquire(idle_input()).await;
    assert_eq!(
        decided,
        RunContinuation::Stop,
        "a pause rejected by the validator does not start the idle count again"
    );
    let goal = harness.goal().await.unwrap();
    assert_eq!(goal.status, GoalStatus::Paused);
    // 模型请求的暂停确实被验证过，并且被驳回：目标是从进行中因为连续空转熔断才停下的。
    assert_eq!(
        evaluator.pause_calls(),
        1,
        "the pause request was validated"
    );
    assert_eq!(
        goal.consecutive_completion_rejections,
        Some(0),
        "the goal did not stop because of rejected completions"
    );
    assert_eq!(
        goal.consecutive_evaluation_failures,
        Some(0),
        "the goal did not stop because of failed evaluations"
    );
}

#[tokio::test]
async fn a_pause_without_evidence_is_not_allowed_without_calling_the_validator() {
    // 规格 UC-GL-04：“无证据 / 无验证器 / 信号已中止 → 直接判为不允许暂停”，不调用模型。
    let evaluator = FakeEvaluator::counting();
    let harness = Harness::new()
        .with_goal(with_status(sample_goal(), GoalStatus::Paused))
        .with_pause_requested_in_run("需要凭据")
        .with_evaluator(Arc::new(evaluator.clone()))
        .with_messages(Vec::new())
        .activated()
        .await;
    let decided = harness
        .inquire(input(LoopOutcome::Completed, InputOrigin::User, false))
        .await;
    assert!(matches!(decided, RunContinuation::Continue { .. }));
    assert_eq!(evaluator.pause_calls(), 0, "no evidence, no model call");
    assert_eq!(harness.goal().await.unwrap().status, GoalStatus::Active);
}

// ---------------------------------------------------------------------------
// 以下是简报的测试没有覆盖、设计里有明确规定的行为。
// ---------------------------------------------------------------------------

/// 一次正常结束的续推询问，这次 Run 的消息从标识为 `first` 的消息开始。
fn input_from(first: &str) -> RunContinuationInput {
    let mut input = input(LoopOutcome::Completed, InputOrigin::User, false);
    input.first_message_id = Some(first.to_owned());
    input
}

#[tokio::test]
async fn the_evaluator_reads_the_evidence_of_this_run_only() {
    // 证据是这次 Run 的消息（设计 7.4.2 节）：上一次 Run 留下的消息不算。
    let evaluator = FakeEvaluator::returning(Evaluation {
        verdict: Verdict::Satisfied,
        reason: String::new(),
    });
    let mut messages = support::assistant_messages(&["上一次 Run 的消息"]);
    messages.push(support::assistant_message("first", "这次 Run 的工作"));
    let harness = Harness::new()
        .with_goal(complete_goal())
        .with_completion_declared_in_run()
        .with_evaluator(Arc::new(evaluator.clone()))
        .with_messages(messages)
        .activated()
        .await;
    harness.inquire(input_from("first")).await;
    let evidence = evaluator.received_evidence();
    assert_eq!(evidence.len(), 1, "the evaluator is called once");
    assert!(evidence[0].contains("这次 Run 的工作"), "{}", evidence[0]);
    assert!(
        !evidence[0].contains("上一次 Run 的消息"),
        "earlier runs are not evidence: {}",
        evidence[0]
    );
}

#[tokio::test]
async fn the_evaluator_receives_the_objective_of_the_goal() {
    let mut goal = complete_goal();
    goal.objective = "把 X 迁移到 Y".into();
    let evaluator = FakeEvaluator::returning(Evaluation {
        verdict: Verdict::Satisfied,
        reason: String::new(),
    });
    let harness = Harness::new()
        .with_goal(goal)
        .with_completion_declared_in_run()
        .with_evaluator(Arc::new(evaluator.clone()))
        .activated()
        .await;
    harness
        .inquire(input(LoopOutcome::Completed, InputOrigin::User, false))
        .await;
    assert_eq!(evaluator.received_objectives(), ["把 X 迁移到 Y"]);
}

#[tokio::test]
async fn without_a_session_service_the_evidence_is_empty_and_the_evaluator_is_still_called() {
    // 设计 7.2.1 节没有把“没有证据”列为不评估的条件：评估器仍然被调用，由它依据空证据判断。
    let evaluator = FakeEvaluator::returning(Evaluation {
        verdict: Verdict::NotSatisfied,
        reason: "没有任何证据".into(),
    });
    let harness = Harness::new()
        .with_goal(complete_goal())
        .with_completion_declared_in_run()
        .with_evaluator(Arc::new(evaluator.clone()))
        .activated()
        .await;
    let decided = harness
        .inquire(input(LoopOutcome::Completed, InputOrigin::User, false))
        .await;
    assert_eq!(evaluator.received_evidence(), [""]);
    assert!(
        matches!(decided, RunContinuation::Continue { .. }),
        "the evaluator's verdict is applied to an empty evidence"
    );
}

#[tokio::test]
async fn a_failed_read_of_the_session_messages_is_an_empty_evidence() {
    let session = FakeSession::new().with_messages(support::assistant_messages(&["工作记录"]));
    session.fail_reads();
    let evaluator = FakeEvaluator::failing();
    let harness = Harness::new()
        .with_goal(complete_goal())
        .with_completion_declared_in_run()
        .with_evaluator(Arc::new(evaluator.clone()))
        .with_session(session.service())
        .activated()
        .await;
    harness
        .inquire(input(LoopOutcome::Completed, InputOrigin::User, false))
        .await;
    assert_eq!(evaluator.received_evidence(), [""]);
}

#[tokio::test]
async fn without_an_evaluator_a_declared_completion_counts_as_a_failed_evaluation() {
    // 没有配置评估器：与配置了评估器但模型服务不在位时结果相同（设计 7.2.5 节）。
    let harness = Harness::new()
        .with_goal(complete_goal())
        .with_completion_declared_in_run()
        .activated()
        .await;
    let decided = harness
        .inquire(input(LoopOutcome::Completed, InputOrigin::User, false))
        .await;
    assert!(matches!(decided, RunContinuation::Continue { .. }));
    assert_eq!(
        harness
            .goal()
            .await
            .unwrap()
            .consecutive_evaluation_failures,
        Some(1)
    );
}

#[tokio::test]
async fn the_evaluation_result_and_the_counters_are_persisted() {
    // 评估次数、两个连续计数和最近一次评估结果要写进元数据：进程重启之后它们还在。
    let meta = support::FakeSessionMeta::new();
    let evaluator = FakeEvaluator::returning(Evaluation {
        verdict: Verdict::Satisfied,
        reason: "都通过了".into(),
    });
    let harness = Harness::new()
        .with_goal(complete_goal())
        .with_completion_declared_in_run()
        .with_meta(meta.clone())
        .with_evaluator(Arc::new(evaluator))
        .activated()
        .await;
    harness
        .inquire(input(LoopOutcome::Completed, InputOrigin::User, false))
        .await;
    let stored: Goal = serde_json::from_value(meta.value("goal", "thread_goal").unwrap()).unwrap();
    assert_eq!(stored.turns_evaluated, 1);
    assert_eq!(
        stored.latest_evaluation.map(|e| (e.result, e.reason)),
        Some(("satisfied".into(), "都通过了".into()))
    );
    assert_eq!(stored.revision, 2, "the evaluation is one write");
}

#[tokio::test]
async fn a_passed_evaluation_clears_the_rejection_count() {
    // 设计 5.3.1 节：评估通过时连续拒绝清零。
    let mut goal = complete_goal();
    goal.consecutive_completion_rejections = Some(2);
    let evaluator = FakeEvaluator::returning(Evaluation {
        verdict: Verdict::Satisfied,
        reason: "都通过了".into(),
    });
    let harness = Harness::new()
        .with_goal(goal)
        .with_completion_declared_in_run()
        .with_evaluator(Arc::new(evaluator))
        .activated()
        .await;
    harness
        .inquire(input(LoopOutcome::Completed, InputOrigin::User, false))
        .await;
    let goal = harness.goal().await.unwrap();
    assert_eq!(goal.status, GoalStatus::Complete);
    assert_eq!(goal.consecutive_completion_rejections, Some(0));
}

#[tokio::test]
async fn the_third_rejected_completion_in_a_row_pauses_the_goal() {
    // 设计 7.5 节：连续拒绝达到 3 次，目标转为暂停，不续推。
    let mut goal = complete_goal();
    goal.consecutive_completion_rejections = Some(2);
    let evaluator = FakeEvaluator::returning(Evaluation {
        verdict: Verdict::NotSatisfied,
        reason: "测试尚未通过".into(),
    });
    let harness = Harness::new()
        .with_goal(goal)
        .with_completion_declared_in_run()
        .with_evaluator(Arc::new(evaluator))
        .activated()
        .await;
    assert_eq!(
        harness
            .inquire(input(LoopOutcome::Completed, InputOrigin::User, false))
            .await,
        RunContinuation::Stop
    );
    let goal = harness.goal().await.unwrap();
    assert_eq!(goal.status, GoalStatus::Paused);
    assert_eq!(goal.consecutive_completion_rejections, Some(3));
}

#[tokio::test]
async fn a_rejected_completion_whose_usage_reaches_the_budget_stops_at_budget_limited() {
    // 评估未通过之后目标回到进行中，这时再判断预算（设计 4.2 节第 9 步在评估之后继续）。预算
    // 触顶时目标转的是 budget_limited，不是续推。
    let mut goal = complete_goal();
    // 这次 Run 用了 15 个 token：加上之后正好到 1000 的预算。
    goal.token_budget = Some(15);
    let evaluator = FakeEvaluator::returning(Evaluation {
        verdict: Verdict::NotSatisfied,
        reason: "测试尚未通过".into(),
    });
    let harness = Harness::new()
        .with_goal(goal)
        .with_completion_declared_in_run()
        .with_evaluator(Arc::new(evaluator))
        .activated()
        .await;
    assert_eq!(
        harness
            .inquire(input(LoopOutcome::Completed, InputOrigin::User, false))
            .await,
        RunContinuation::Stop
    );
    let goal = harness.goal().await.unwrap();
    assert_eq!(goal.status, GoalStatus::BudgetLimited);
    assert_eq!(goal.tokens_used, 15);
}

#[tokio::test]
async fn a_goal_changed_during_the_evaluation_is_not_overwritten_and_not_continued() {
    // 评估进行期间目标被用户改过（这里清除了它）：版本号对不上，评估结论不写入，也不续推
    // （设计 4.4 节、5.4.3 节）。
    let held = FakeEvaluator::held();
    let harness = Harness::new()
        .with_goal(complete_goal())
        .with_completion_declared_in_run()
        .with_evaluator(Arc::new(held.clone()))
        .activated()
        .await;
    let inquire = harness.inquire(input(LoopOutcome::Completed, InputOrigin::User, false));
    let change = async {
        held.wait_for_calls(1).await;
        harness.service().clear(&"s".into()).await.unwrap();
        held.release();
    };
    let (decided, ()) = tokio::join!(inquire, change);
    assert_eq!(decided, RunContinuation::Stop);
    assert!(
        harness.goal().await.is_none(),
        "the user's change stands: the evaluation does not bring the goal back"
    );
}

#[tokio::test]
async fn an_evaluation_based_on_an_outdated_goal_is_not_written() {
    // 评估进行期间用户改了目标（这里调整了预算）：目标还在，但版本号变了。评估所依据的证据没有
    // 变，所以结论仍然写入，只是按新的版本号写：用户的改动保留，目标不会留在没有经过评估的
    // `complete` 上（设计 5.4.3 节）。
    let held = FakeEvaluator::held_returning(Evaluation {
        verdict: Verdict::Satisfied,
        reason: "都通过了".into(),
    });
    let harness = Harness::new()
        .with_goal(complete_goal())
        .with_completion_declared_in_run()
        .with_evaluator(Arc::new(held.clone()))
        .activated()
        .await;
    let inquire = harness.inquire(input(LoopOutcome::Completed, InputOrigin::User, false));
    let change = async {
        held.wait_for_calls(1).await;
        harness
            .service()
            .set_budget(&"s".into(), Some(5_000))
            .await
            .unwrap();
        held.release();
    };
    let (decided, ()) = tokio::join!(inquire, change);
    assert_eq!(decided, RunContinuation::Stop);
    let goal = harness.goal().await.unwrap();
    assert_eq!(goal.status, GoalStatus::Complete);
    assert_eq!(goal.turns_evaluated, 1, "the evaluation is written");
    assert_eq!(goal.token_budget, Some(5_000), "the user's change stands");
}

#[tokio::test]
async fn an_evaluation_whose_goal_was_cleared_meanwhile_leaves_the_goal_cleared() {
    // 评估进行期间目标被用户清除：版本号对不上，重试写入时读不到目标。结论不写入，也不续推，
    // 目标保持“不存在”。
    let held = FakeEvaluator::held();
    let harness = Harness::new()
        .with_goal(complete_goal())
        .with_completion_declared_in_run()
        .with_evaluator(Arc::new(held.clone()))
        .activated()
        .await;
    let inquire = harness.inquire(input(LoopOutcome::Completed, InputOrigin::User, false));
    let change = async {
        held.wait_for_calls(1).await;
        harness.service().clear(&"s".into()).await.unwrap();
        held.release();
    };
    let (decided, ()) = tokio::join!(inquire, change);
    assert_eq!(decided, RunContinuation::Stop);
    assert!(harness.goal().await.is_none(), "the goal stays cleared");
}

#[tokio::test]
async fn a_rejected_evaluation_whose_goal_was_cleared_meanwhile_leaves_the_goal_cleared() {
    // 同上，评估的结论是“未通过”：目标同样不会被这次评估带回来。
    let held = FakeEvaluator::held_returning(Evaluation {
        verdict: Verdict::NotSatisfied,
        reason: "测试尚未通过".into(),
    });
    let harness = Harness::new()
        .with_goal(complete_goal())
        .with_completion_declared_in_run()
        .with_evaluator(Arc::new(held.clone()))
        .activated()
        .await;
    let inquire = harness.inquire(input(LoopOutcome::Completed, InputOrigin::User, false));
    let change = async {
        held.wait_for_calls(1).await;
        harness.service().clear(&"s".into()).await.unwrap();
        held.release();
    };
    let (decided, ()) = tokio::join!(inquire, change);
    assert_eq!(decided, RunContinuation::Stop);
    assert!(harness.goal().await.is_none(), "the goal stays cleared");
}

#[tokio::test]
async fn an_evaluation_that_cannot_be_written_leaves_the_goal_complete_and_stops() {
    // 评估期间存储开始拒绝写入：结论写不进去。保持现状——目标停在声明时的 `complete`，不续推。
    let held = FakeEvaluator::held();
    let meta = support::FakeSessionMeta::new();
    let harness = Harness::new()
        .with_goal(complete_goal())
        .with_completion_declared_in_run()
        .with_meta(meta.clone())
        .with_evaluator(Arc::new(held.clone()))
        .activated()
        .await;
    let inquire = harness.inquire(input(LoopOutcome::Completed, InputOrigin::User, false));
    let change = async {
        held.wait_for_calls(1).await;
        meta.refuse_writes();
        held.release();
    };
    let (decided, ()) = tokio::join!(inquire, change);
    assert_eq!(decided, RunContinuation::Stop);
    let goal = harness.goal().await.unwrap();
    assert_eq!(goal.status, GoalStatus::Complete);
    assert_eq!(goal.turns_evaluated, 0);
}

#[tokio::test]
async fn the_time_a_goal_spends_paused_by_an_evaluation_is_not_counted() {
    // 评估判定阻塞让目标转为暂停：从写入的那一刻起计暂停的时间，不计入已用时长（设计 Q-15）。
    // 经 `record` 写入状态变化时要更新暂停计时，这是它与 `revise` 的区别。
    let evaluator = FakeEvaluator::returning(Evaluation {
        verdict: Verdict::Blocked,
        reason: "需要用户提供凭据".into(),
    });
    let harness = Harness::new()
        .with_goal(complete_goal())
        .with_completion_declared_in_run()
        .with_evaluator(Arc::new(evaluator))
        .activated()
        .await;
    harness
        .inquire(input(LoopOutcome::Completed, InputOrigin::User, false))
        .await;
    assert_eq!(harness.goal().await.unwrap().status, GoalStatus::Paused);

    // 目标暂停了 600 秒，用户恢复它，之后又运行了 40 秒。
    harness.advance_clock(600);
    harness.service().resume(&"s".into()).await.unwrap();
    harness.after_turn_end_for(turn_usage(5), 40).await;
    let goal = harness.goal().await.unwrap();
    // 如果暂停没有开始计时，这 640 秒都会被算成运行时间。
    assert_eq!(
        goal.time_used_seconds, 40,
        "only the time after the user resumed the goal is counted"
    );
}

#[tokio::test]
async fn a_pause_request_left_by_an_earlier_run_is_not_validated_again() {
    // 读取即清除：模型的一次暂停请求只验证一次。第一次验证的结论是“不允许暂停”，目标回到进行中
    // 并续推。之后用户自己暂停了目标，再有一次 Run 正常结束：这个暂停不是模型请求的，验证器
    // 不能再被调用，更不能把用户的暂停改掉。
    let evaluator = FakeEvaluator::counting().with_pause_verdict(PauseVerdict::Continue, "");
    let harness = Harness::new()
        .with_goal(with_status(sample_goal(), GoalStatus::Paused))
        .with_pause_requested_in_run("需要凭据")
        .with_evaluator(Arc::new(evaluator.clone()))
        .with_messages(support::assistant_messages(&["迁移到一半"]))
        .activated()
        .await;
    assert!(matches!(
        harness
            .inquire(input(LoopOutcome::Completed, InputOrigin::User, false))
            .await,
        RunContinuation::Continue { .. }
    ));
    assert_eq!(evaluator.pause_calls(), 1);
    assert_eq!(harness.goal().await.unwrap().status, GoalStatus::Active);

    harness.service().pause(&"s".into()).await.unwrap();
    assert_eq!(
        harness
            .inquire(input(LoopOutcome::Completed, InputOrigin::User, false))
            .await,
        RunContinuation::Stop
    );
    assert_eq!(
        evaluator.pause_calls(),
        1,
        "the old request is not validated again"
    );
    assert_eq!(
        harness.goal().await.unwrap().status,
        GoalStatus::Paused,
        "the user's pause stands"
    );
}

#[tokio::test]
async fn an_interrupted_run_does_not_validate_a_pause_the_model_requested() {
    // 这次 Run 被用户中断：模型在这次 Run 里请求的暂停不验证（设计 7.3.3 节），目标保持暂停。
    let evaluator = FakeEvaluator::counting();
    let harness = Harness::new()
        .with_goal(with_status(sample_goal(), GoalStatus::Paused))
        .with_pause_requested_in_run("需要凭据")
        .with_evaluator(Arc::new(evaluator.clone()))
        .with_messages(support::assistant_messages(&["迁移到一半"]))
        .activated()
        .await;
    let mut aborted = input(LoopOutcome::Completed, InputOrigin::User, false);
    aborted.abort_requested = true;
    assert_eq!(harness.inquire(aborted).await, RunContinuation::Stop);
    assert_eq!(evaluator.pause_calls(), 0);
    assert_eq!(harness.goal().await.unwrap().status, GoalStatus::Paused);
}

#[tokio::test]
async fn a_pause_the_user_asked_for_is_not_validated() {
    // 用户暂停目标时没有“模型请求暂停”的记录：不调用验证器。
    let evaluator = FakeEvaluator::counting();
    let harness = Harness::new()
        .with_goal(with_status(sample_goal(), GoalStatus::Paused))
        .with_evaluator(Arc::new(evaluator.clone()))
        .with_messages(support::assistant_messages(&["迁移到一半"]))
        .activated()
        .await;
    assert_eq!(
        harness
            .inquire(input(LoopOutcome::Completed, InputOrigin::User, false))
            .await,
        RunContinuation::Stop
    );
    assert_eq!(evaluator.pause_calls(), 0);
    assert_eq!(harness.goal().await.unwrap().status, GoalStatus::Paused);
}

#[tokio::test]
async fn the_pause_validator_receives_the_reason_and_the_checkpoint_policy() {
    let mut goal = with_status(sample_goal(), GoalStatus::Paused);
    goal.checkpoint_policy = Some(
        context_management_contracts::transcript::transcript::GoalCheckpointPolicy {
            stage_boundary_pause: true,
            source: "objective".into(),
        },
    );
    let evaluator = FakeEvaluator::counting();
    let harness = Harness::new()
        .with_goal(goal)
        .with_pause_requested_in_run("完成了一个阶段")
        .with_evaluator(Arc::new(evaluator.clone()))
        .with_messages(support::assistant_messages(&["阶段一完成"]))
        .activated()
        .await;
    harness
        .inquire(input(LoopOutcome::Completed, InputOrigin::User, false))
        .await;
    let inputs = evaluator.received_pause_inputs();
    assert_eq!(inputs.len(), 1);
    assert!(inputs[0].0.contains("阶段一完成"), "{}", inputs[0].0);
    assert_eq!(inputs[0].1, "完成了一个阶段");
    assert!(
        inputs[0].2,
        "the checkpoint policy allows a pause at a stage boundary"
    );
}

#[tokio::test]
async fn a_goal_overwritten_by_the_evaluation_write_is_not_continued() {
    // 评估结论写入之后被别的写入方覆盖：本次变更没有生效，不续推（设计 5.4.3 节）。
    let meta = support::FakeSessionMeta::new();
    let evaluator = FakeEvaluator::returning(Evaluation {
        verdict: Verdict::NotSatisfied,
        reason: "测试尚未通过".into(),
    });
    let harness = Harness::new()
        .with_goal(complete_goal())
        .with_completion_declared_in_run()
        .with_meta(meta.clone())
        .with_evaluator(Arc::new(evaluator))
        .activated()
        .await;
    let mut other = sample_goal();
    other.revision = 7;
    meta.overwrite_on_next_write(serde_json::to_value(&other).expect("a goal serializes"));
    assert_eq!(
        harness
            .inquire(input(LoopOutcome::Completed, InputOrigin::User, false))
            .await,
        RunContinuation::Stop
    );
    assert_eq!(harness.goal().await.unwrap().revision, 7);
}

// ---------------------------------------------------------------------------
// 审查修复：解析不了的回复、连续空转的熔断
// ---------------------------------------------------------------------------

#[tokio::test]
async fn a_reply_without_a_verdict_is_an_evaluation_failure_not_a_pass() {
    // 模型没有按约定的格式回答，回复里也没有结论标签，只是用一句话说明“还没达成”。这样的回复
    // 得不出结论，按评估失败处理：目标回到进行中，连续评估失败加一。绝不能因为句子里有
    // satisfied 这个词就判定目标达成。
    let model = support::FakeModel::replying("The goal is not satisfied yet: tests fail.");
    let harness = Harness::new()
        .with_goal(complete_goal())
        .with_completion_declared_in_run()
        .with_evaluator(Arc::new(ModelGoalEvaluator::new(
            Arc::new(model),
            ModelRole::Small,
        )))
        .activated()
        .await;
    let decided = harness
        .inquire(input(LoopOutcome::Completed, InputOrigin::User, false))
        .await;
    assert!(
        matches!(decided, RunContinuation::Continue { .. }),
        "an unparseable reply is a failed evaluation and continues the goal: {decided:?}"
    );
    let goal = harness.goal().await.unwrap();
    assert_eq!(goal.status, GoalStatus::Active);
    assert_eq!(goal.consecutive_evaluation_failures, Some(1));
    assert_eq!(
        goal.consecutive_completion_rejections,
        Some(0),
        "a failed evaluation is not a rejected completion"
    );
    assert_eq!(
        goal.latest_evaluation.map(|evaluation| evaluation.result),
        Some("failed".into())
    );
}

#[tokio::test]
async fn a_negated_verdict_after_a_label_is_not_a_pass() {
    // 回复里有结论标签，标签后面是“not satisfied”：取值前面还有一个词，不采用它。按“有结论，但
    // 不是标准取值”处理，也就是评估未通过：目标回到进行中，连续拒绝加一，不进入完成状态。
    let model = support::FakeModel::replying("verdict: not satisfied");
    let harness = Harness::new()
        .with_goal(complete_goal())
        .with_completion_declared_in_run()
        .with_evaluator(Arc::new(ModelGoalEvaluator::new(
            Arc::new(model),
            ModelRole::Small,
        )))
        .activated()
        .await;
    let decided = harness
        .inquire(input(LoopOutcome::Completed, InputOrigin::User, false))
        .await;
    assert!(
        matches!(decided, RunContinuation::Continue { .. }),
        "a negated verdict is not a pass and continues the goal: {decided:?}"
    );
    let goal = harness.goal().await.unwrap();
    assert_eq!(goal.status, GoalStatus::Active);
    assert_eq!(
        goal.consecutive_completion_rejections,
        Some(1),
        "the reply counts as a rejected completion"
    );
    assert_eq!(
        goal.consecutive_evaluation_failures,
        Some(0),
        "the reply gave a verdict, so it is not a failed evaluation"
    );
    assert_eq!(
        goal.latest_evaluation.map(|evaluation| evaluation.result),
        Some("needs_revision".into())
    );
}

#[tokio::test]
async fn a_negated_pause_verdict_after_a_label_does_not_allow_the_pause() {
    // 暂停验证的回复是 `verdict: do not allow_pause`：取值前面还有别的词，不采用它。按“不允许
    // 暂停”处理，目标回到进行中并续推，不能停在一次不该停的暂停上。
    let model = support::FakeModel::replying("verdict: do not allow_pause");
    let harness = Harness::new()
        .with_goal(with_status(sample_goal(), GoalStatus::Paused))
        .with_pause_requested_in_run("需要凭据")
        .with_evaluator(Arc::new(ModelGoalEvaluator::new(
            Arc::new(model),
            ModelRole::Small,
        )))
        .with_messages(support::assistant_messages(&["迁移完成了一半"]))
        .activated()
        .await;
    let decided = harness
        .inquire(input(LoopOutcome::Completed, InputOrigin::User, false))
        .await;
    assert!(
        matches!(decided, RunContinuation::Continue { .. }),
        "a negated pause verdict does not allow the pause: {decided:?}"
    );
    assert_eq!(harness.goal().await.unwrap().status, GoalStatus::Active);
}

#[tokio::test]
async fn a_positive_verdict_followed_by_a_contradiction_is_not_a_pass() {
    // 回复是 `verdict: satisfied, but the tests fail`：肯定的取值后面跟着别的词，这些词推翻了它。
    // 不采用这个取值，按评估未通过处理：目标回到进行中并续推，不进入完成状态。
    let model = support::FakeModel::replying("verdict: satisfied, but the tests fail");
    let harness = Harness::new()
        .with_goal(complete_goal())
        .with_completion_declared_in_run()
        .with_evaluator(Arc::new(ModelGoalEvaluator::new(
            Arc::new(model),
            ModelRole::Small,
        )))
        .activated()
        .await;
    let decided = harness
        .inquire(input(LoopOutcome::Completed, InputOrigin::User, false))
        .await;
    assert!(
        matches!(decided, RunContinuation::Continue { .. }),
        "a positive verdict followed by other words is not a pass: {decided:?}"
    );
    let goal = harness.goal().await.unwrap();
    assert_eq!(goal.status, GoalStatus::Active);
    assert_eq!(
        goal.consecutive_completion_rejections,
        Some(1),
        "the reply counts as a rejected completion"
    );
    assert_eq!(
        goal.latest_evaluation.map(|evaluation| evaluation.result),
        Some("needs_revision".into())
    );
}

#[tokio::test]
async fn a_pause_verdict_followed_by_a_contradiction_does_not_allow_the_pause() {
    // 暂停验证的回复是 `verdict: allow_pause, but the work can continue`：肯定的取值后面跟着别的词。
    // 不采用这个取值，按“不允许暂停”处理：目标回到进行中并续推。
    let model = support::FakeModel::replying("verdict: allow_pause, but the work can continue");
    let harness = Harness::new()
        .with_goal(with_status(sample_goal(), GoalStatus::Paused))
        .with_pause_requested_in_run("需要凭据")
        .with_evaluator(Arc::new(ModelGoalEvaluator::new(
            Arc::new(model),
            ModelRole::Small,
        )))
        .with_messages(support::assistant_messages(&["迁移完成了一半"]))
        .activated()
        .await;
    let decided = harness
        .inquire(input(LoopOutcome::Completed, InputOrigin::User, false))
        .await;
    assert!(
        matches!(decided, RunContinuation::Continue { .. }),
        "a positive pause verdict followed by other words does not allow the pause: {decided:?}"
    );
    assert_eq!(harness.goal().await.unwrap().status, GoalStatus::Active);
}

/// 一个每次评估都返回“未通过”的评估器。
fn rejecting_evaluator() -> Arc<dyn GoalEvaluator> {
    Arc::new(FakeEvaluator::returning(Evaluation {
        verdict: Verdict::NotSatisfied,
        reason: "测试尚未通过".into(),
    }))
}

/// 模型在这一轮结束时声明完成：把目标写成等待评估。
async fn declare_complete(harness: &Harness) {
    let revision = harness.goal().await.unwrap().revision;
    harness
        .service()
        .mark_model_update(&"s".into(), revision, GoalAction::DeclareComplete)
        .await
        .expect("the model declares the goal complete");
}

#[tokio::test]
async fn rejected_and_plain_idle_rounds_add_up_to_the_idle_breaker() {
    // 设计 7.5 节：连续空转的计数在“评估未通过，且这一轮没有任何工具调用”时加一，达到上限时
    // 目标转为暂停。评估未通过让目标从 complete 回到 active，这一步不能把连续空转的轮数清零。
    //
    // 让目标停下的必须是连续空转这一条熔断，所以另外两条计数都不能达到上限。被拒绝的声明每
    // 一次都让连续拒绝加一，所以只安排一次：前两轮是模型没有声明完成的普通空转轮，第三轮才
    // 声明完成并被拒绝。停下来时连续拒绝是 1，连续评估失败是 0，两条都没有达到上限。
    let harness = Harness::new()
        .with_goal(sample_goal())
        .with_evaluator(rejecting_evaluator())
        .activated()
        .await;

    for round in 1..=2 {
        assert!(
            matches!(
                harness.inquire(idle_input()).await,
                RunContinuation::Continue { .. }
            ),
            "idle round #{round} continues the goal"
        );
    }
    assert_eq!(harness.goal().await.unwrap().idle_rounds, 2);

    // 第三轮：模型声明完成，评估未通过。目标从 complete 回到 active；如果这一步把连续空转清零，
    // 这一轮就是第一轮空转，目标会继续。
    declare_complete(&harness).await;
    assert_eq!(
        harness.inquire(idle_input()).await,
        RunContinuation::Stop,
        "the third idle round in a row, a rejected completion, trips the idle breaker"
    );
    let goal = harness.goal().await.unwrap();
    assert_eq!(goal.status, GoalStatus::Paused);
    // 连续空转的轮数只在续推时写入。熔断的那一轮不续推，判断的是“这一轮如果续推就是第 3 轮”，
    // 所以存下来的轮数停在 2。
    assert_eq!(goal.idle_rounds, 2);
    assert_eq!(
        goal.consecutive_completion_rejections,
        Some(1),
        "the goal did not stop because of rejected completions"
    );
    assert_eq!(
        goal.consecutive_evaluation_failures,
        Some(0),
        "the goal did not stop because of failed evaluations"
    );
}

#[tokio::test]
async fn every_idle_rejected_completion_counts_toward_the_idle_breaker() {
    // 模型每一轮都声明完成、每一轮都被拒绝、每一轮都没有工具调用：连续空转和连续拒绝各自加一，
    // 两条熔断在第 3 轮同时达到上限。缺陷是每轮评估未通过之后连续空转都被清零，那样第二轮之后
    // 连续空转是 1 而不是 2；这里固定它跟着累计。
    let harness = Harness::new()
        .with_goal(sample_goal())
        .with_evaluator(rejecting_evaluator())
        .activated()
        .await;

    for round in 1..=2 {
        declare_complete(&harness).await;
        assert!(
            matches!(
                harness.inquire(idle_input()).await,
                RunContinuation::Continue { .. }
            ),
            "idle rejected completion #{round} continues the goal"
        );
    }
    let goal = harness.goal().await.unwrap();
    assert_eq!(goal.status, GoalStatus::Active);
    assert_eq!(
        goal.idle_rounds, 2,
        "a rejected completion that goes back to active keeps the idle count"
    );

    declare_complete(&harness).await;
    assert_eq!(
        harness.inquire(idle_input()).await,
        RunContinuation::Stop,
        "the third idle rejected completion in a row stops the goal"
    );
    assert_eq!(harness.goal().await.unwrap().status, GoalStatus::Paused);
}

#[tokio::test]
async fn a_failed_evaluation_that_goes_back_to_active_keeps_the_idle_count() {
    // 评估失败同样让目标从 complete 回到 active，连续空转也不清零。评估失败只安排一次，夹在两轮
    // 普通的空转轮之间：第三轮是普通空转轮，这时连续评估失败只有 1，让目标停下的只能是连续空转。
    let harness = Harness::new()
        .with_goal(sample_goal())
        .with_evaluator(Arc::new(FakeEvaluator::failing()))
        .activated()
        .await;

    assert!(matches!(
        harness.inquire(idle_input()).await,
        RunContinuation::Continue { .. }
    ));
    declare_complete(&harness).await;
    assert!(
        matches!(
            harness.inquire(idle_input()).await,
            RunContinuation::Continue { .. }
        ),
        "a failed evaluation continues the goal"
    );
    let goal = harness.goal().await.unwrap();
    assert_eq!(goal.status, GoalStatus::Active);
    assert_eq!(
        goal.idle_rounds, 2,
        "a failed evaluation that goes back to active keeps the idle count"
    );

    assert_eq!(
        harness.inquire(idle_input()).await,
        RunContinuation::Stop,
        "the third idle round trips the idle breaker"
    );
    let goal = harness.goal().await.unwrap();
    assert_eq!(goal.status, GoalStatus::Paused);
    assert_eq!(
        goal.consecutive_evaluation_failures,
        Some(1),
        "the goal did not stop because of failed evaluations"
    );
}

#[tokio::test]
async fn a_goal_modified_while_active_starts_the_idle_count_again() {
    // 设计 7.5.2 节的“目标被修改”：用户重新提交同一个目标（可以同时改预算）时连续空转清零。目标
    // 此时是进行中的，没有发生“从暂停或预算用完回到进行中”的状态变化，清零要由这条入口自己
    // 负责。
    let harness = Harness::new().with_goal(sample_goal()).activated().await;
    for _ in 0..2 {
        assert!(matches!(
            harness.inquire(idle_input()).await,
            RunContinuation::Continue { .. }
        ));
    }
    assert_eq!(harness.goal().await.unwrap().idle_rounds, 2);

    let SetOutcome::Updated(updated) = harness
        .service()
        .set(
            &"s".into(),
            sample_goal().objective.as_str(),
            Some(5_000),
            false,
        )
        .await
        .unwrap()
    else {
        panic!("re-submitting the same objective updates the goal");
    };
    assert_eq!(updated.status, GoalStatus::Active);
    assert_eq!(
        updated.idle_rounds, 0,
        "the returned goal carries the count that starts again"
    );
    assert_eq!(harness.goal().await.unwrap().idle_rounds, 0);
    // 计数从零开始：这一轮是第一轮空转，不会熔断。
    assert!(
        matches!(
            harness.inquire(idle_input()).await,
            RunContinuation::Continue { .. }
        ),
        "an idle round after the goal was modified continues instead of tripping the breaker"
    );
    assert_eq!(harness.goal().await.unwrap().idle_rounds, 1);
}
