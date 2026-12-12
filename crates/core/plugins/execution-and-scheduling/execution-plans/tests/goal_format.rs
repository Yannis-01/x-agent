//! 状态文本与替换确认提示的集成测试入口：`/goal` 查询时显示的文本，以及替换目标前的确认提示。

use codeagent_plugin_execution_plans::goal::format::{replacement_prompt, status_text};
use codeagent_plugin_execution_plans::goal::state::GoalStatus;
use context_management_contracts::transcript::transcript::{
    GoalCheckpointPolicy, GoalLatestEvaluation,
};

#[path = "support/mod.rs"]
mod support;
use support::{sample_goal, sample_goal_with_status};

#[test]
fn without_a_goal_the_status_says_so_and_shows_how_to_create_one() {
    let text = status_text(None);
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 3);
    assert_eq!(lines[0], "目标");
    assert_eq!(lines[1], "状态：无");
    assert!(lines[2].contains("/goal <目标文本>"), "{}", lines[2]);
    assert!(
        lines[2].contains("/goal --tokens 100k <目标文本>"),
        "{}",
        lines[2]
    );
}

#[test]
fn an_active_goal_shows_its_objective_usage_and_commands() {
    let mut goal = sample_goal();
    goal.tokens_used = 1_234;
    goal.time_used_seconds = 65;
    let text = status_text(Some(&goal));
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(
        lines,
        vec![
            "目标",
            "状态：进行中",
            "目标文本：迁移到 Y",
            "已用时长：1m",
            "已用 token：1K",
            "token 预算：1K",
            "可用命令：/goal pause、/goal clear、/goal budget 200k",
        ]
    );
}

#[test]
fn a_paused_goal_offers_resume() {
    let mut goal = sample_goal_with_status(GoalStatus::Paused);
    goal.token_budget = None;
    let text = status_text(Some(&goal));
    assert!(text.contains("状态：已暂停"), "{text}");
    assert!(text.contains("目标文本：迁移到 Y"), "{text}");
    assert!(text.contains("已用时长："), "{text}");
    assert!(text.contains("已用 token："), "{text}");
    assert!(
        text.contains("可用命令：/goal resume、/goal clear"),
        "{text}"
    );
    assert!(
        !text.contains("/goal pause"),
        "a paused goal cannot be paused: {text}"
    );
}

#[test]
fn a_budget_limited_goal_offers_a_new_budget() {
    let goal = sample_goal_with_status(GoalStatus::BudgetLimited);
    let text = status_text(Some(&goal));
    assert!(text.contains("状态：预算用完"), "{text}");
    assert!(text.contains("目标文本：迁移到 Y"), "{text}");
    assert!(text.contains("已用时长："), "{text}");
    assert!(text.contains("已用 token："), "{text}");
    assert!(
        text.contains("可用命令：/goal budget 200k、/goal clear"),
        "{text}"
    );
    assert!(
        !text.contains("/goal resume"),
        "a budget-limited goal is resumed by raising the budget: {text}"
    );
}

#[test]
fn a_complete_goal_shows_how_to_create_a_new_one() {
    let goal = sample_goal_with_status(GoalStatus::Complete);
    let text = status_text(Some(&goal));
    assert!(text.contains("状态：已达成"), "{text}");
    assert!(text.contains("目标文本：迁移到 Y"), "{text}");
    assert!(text.contains("已用时长："), "{text}");
    assert!(text.contains("已用 token："), "{text}");
    assert!(
        text.contains("可用命令：/goal <目标文本>、/goal clear"),
        "{text}"
    );
}

#[test]
fn a_goal_without_a_budget_has_no_budget_line() {
    let mut goal = sample_goal();
    goal.token_budget = None;
    let text = status_text(Some(&goal));
    assert!(!text.contains("预算"), "{text}");
}

#[test]
fn an_evaluation_is_shown_with_its_result_and_reason() {
    let mut goal = sample_goal();
    goal.latest_evaluation = Some(GoalLatestEvaluation {
        result: "needs_revision".into(),
        reason: "本轮完成度：60%（估算）\n整体目标完成度：40%（估算）\n剩余缺口：测试未通过".into(),
        evaluated_at: 1,
    });
    let text = status_text(Some(&goal));
    assert!(text.contains("最近一次评估：需修订"), "{text}");
    assert!(text.contains("进度看板："), "{text}");
    assert!(text.contains("剩余缺口：测试未通过"), "{text}");
}

#[test]
fn an_evaluation_without_a_reason_has_no_progress_board() {
    // 评估失败时没有理由（最近一次评估的结果是“评估失败”，理由是空串）。结果照常显示，“进度
    // 看板”后面没有内容，所以这一行和理由这一行都不输出。
    let mut goal = sample_goal();
    goal.turns_evaluated = 1;
    goal.latest_evaluation = Some(GoalLatestEvaluation {
        result: "failed".into(),
        reason: "  \n ".into(),
        evaluated_at: 1,
    });
    let text = status_text(Some(&goal));
    assert!(text.contains("最近一次评估：评估失败"), "{text}");
    assert!(!text.contains("进度看板"), "{text}");
    // 理由只有一部分是空白时不丢：去掉首尾空白后还有内容，照常输出。
    goal.latest_evaluation = Some(GoalLatestEvaluation {
        result: "needs_revision".into(),
        reason: "  测试未通过 \n".into(),
        evaluated_at: 1,
    });
    let text = status_text(Some(&goal));
    assert!(text.contains("进度看板："), "{text}");
    assert!(text.contains("测试未通过"), "{text}");
}

#[test]
fn a_goal_that_was_never_evaluated_has_no_evaluation_lines() {
    let text = status_text(Some(&sample_goal()));
    assert!(!text.contains("最近一次评估"), "{text}");
    assert!(!text.contains("进度看板"), "{text}");
    assert!(!text.contains("已评估"), "{text}");
}

#[test]
fn the_evaluated_count_appears_only_after_an_evaluation() {
    let mut goal = sample_goal();
    goal.turns_evaluated = 2;
    let text = status_text(Some(&goal));
    assert!(text.contains("已评估轮数：2"), "{text}");
    let mut uncounted = sample_goal();
    uncounted.turns_evaluated = 0;
    assert!(
        !status_text(Some(&uncounted)).contains("已评估轮数"),
        "{}",
        status_text(Some(&uncounted))
    );
}

#[test]
fn a_stage_boundary_policy_is_shown_as_inferred_from_the_objective() {
    let mut goal = sample_goal();
    goal.checkpoint_policy = Some(GoalCheckpointPolicy {
        stage_boundary_pause: true,
        source: "objective".into(),
    });
    let text = status_text(Some(&goal));
    assert!(
        text.contains("检查点策略：在阶段边界暂停（从目标文本推断）"),
        "{text}"
    );
}

#[test]
fn a_goal_without_a_policy_has_no_policy_line() {
    assert!(!status_text(Some(&sample_goal())).contains("检查点策略"));
}

#[test]
fn usage_is_written_in_the_units_of_the_reference_format() {
    let mut goal = sample_goal();
    goal.tokens_used = 999;
    goal.time_used_seconds = 59;
    goal.token_budget = Some(999);
    let small = status_text(Some(&goal));
    assert!(small.contains("已用时长：59s"), "{small}");
    assert!(small.contains("已用 token：999"), "{small}");
    assert!(small.contains("token 预算：999"), "{small}");

    // 已用 token 和已用时长四舍五入到整数单位；token 预算保留一位小数。同一个数值因此可以有
    // 两种写法：150 万作为已用量是 2M（1.5 进位），作为预算是 1.5M。
    goal.tokens_used = 1_500_000;
    goal.time_used_seconds = 3_600;
    goal.token_budget = Some(1_500_000);
    let large = status_text(Some(&goal));
    assert!(large.contains("已用时长：1h"), "{large}");
    assert!(large.contains("已用 token：2M"), "{large}");
    assert!(large.contains("token 预算：1.5M"), "{large}");

    // 预算保留的一位小数同样四舍五入；小数部分为 0 时只写整数部分。
    goal.tokens_used = 1_234;
    goal.time_used_seconds = 7_200;
    goal.token_budget = Some(1_234_000);
    let mixed = status_text(Some(&goal));
    assert!(mixed.contains("已用 token：1K"), "{mixed}");
    assert!(mixed.contains("token 预算：1.2M"), "{mixed}");
    assert!(mixed.contains("已用时长：2h"), "{mixed}");
    goal.token_budget = Some(1_000_000);
    assert!(status_text(Some(&goal)).contains("token 预算：1M"));
}

#[test]
fn usage_is_rounded_half_up_to_the_nearest_unit() {
    let mut goal = sample_goal();
    goal.token_budget = None;
    // 不足半个单位的进不上去，达到半个单位的进位。
    for (seconds, minutes) in [(89, "1m"), (90, "2m"), (3_599, "60m")] {
        goal.time_used_seconds = seconds;
        assert!(
            status_text(Some(&goal)).contains(&format!("已用时长：{minutes}")),
            "{seconds} seconds"
        );
    }
    for (tokens, used) in [(1_499, "1K"), (1_500, "2K"), (999_999, "1000K")] {
        goal.tokens_used = tokens;
        assert!(
            status_text(Some(&goal)).contains(&format!("已用 token：{used}")),
            "{tokens} tokens"
        );
    }
}

#[test]
fn a_replacement_prompt_has_the_five_documented_lines() {
    let text = replacement_prompt("把 X 迁移到 Y 并跑通测试", "完成迁移", None);
    assert_eq!(
        text,
        concat!(
            "Replace the current goal?\n",
            "Current: 把 X 迁移到 Y 并跑通测试\n",
            "New: 完成迁移\n",
            "To confirm replacement, run: /goal --confirm 完成迁移\n",
            "To keep the current goal, do not run the confirmation command.",
        )
    );
    assert_eq!(text.lines().count(), 5);
}

#[test]
fn a_replacement_prompt_with_a_budget_carries_the_budget_in_the_confirm_command() {
    let text = replacement_prompt("把 X 迁移到 Y", "完成迁移", Some(200_000));
    assert_eq!(
        text,
        concat!(
            "Replace the current goal?\n",
            "Current: 把 X 迁移到 Y\n",
            "New: 完成迁移\n",
            "To confirm replacement, run: /goal --confirm --tokens 200000 完成迁移\n",
            "To keep the current goal, do not run the confirmation command.",
        )
    );
}
