//! goal 对外格式的测试入口：检查点策略的推断是纯函数，`to_wire` 的转换也在这里覆盖。

use codeagent_plugin_execution_plans::goal::state::GoalStatus;
use codeagent_plugin_execution_plans::goal::wire::{checkpoint_policy_from_objective, to_wire};
use context_management_contracts::transcript::transcript::GoalLatestEvaluation;

#[path = "support/mod.rs"]
mod support;
use support::{sample_goal, sample_goal_with_status};

#[test]
fn an_objective_that_pauses_at_stage_boundaries_gets_the_policy() {
    let policy = checkpoint_policy_from_objective("分三个阶段完成迁移，每个阶段结束后暂停等我确认")
        .expect("an objective that pauses at stage boundaries gets the policy");
    assert!(policy.stage_boundary_pause);
    assert_eq!(policy.source, "objective");
    assert!(
        checkpoint_policy_from_objective(
            "Migrate the module. Pause at each checkpoint for review."
        )
        .is_some()
    );
}

#[test]
fn an_objective_without_both_kinds_of_words_has_no_policy() {
    assert!(checkpoint_policy_from_objective("把 X 模块迁移到 Y 接口并跑通测试").is_none());
    // 只有“阶段”，没有暂停或检查的意思。
    assert!(checkpoint_policy_from_objective("分三个阶段完成迁移").is_none());
    // 只有“确认”，没有阶段的意思。
    assert!(checkpoint_policy_from_objective("完成后确认结果").is_none());
}

#[test]
fn a_partly_negated_pause_request_still_has_a_policy() {
    // 这一句按窗口规则得到的是“有策略”：否定词只否定它附近的关键词。“停下来”离“不用”8 个
    // 字符，被否定；“确认”离“不用”11 个字符，超出 8 个字符的窗口，没有被否定。目标文本里
    // 因此还有一个没有被否定的“暂停或检查”类关键词。
    assert!(
        checkpoint_policy_from_objective("分三个阶段完成迁移，不用在每个阶段结束后停下来确认")
            .is_some()
    );
    assert!(
        checkpoint_policy_from_objective(
            "Work in milestones; there is no need to stop for confirmation."
        )
        .is_none()
    );
}

// 以下是简报的测试没有覆盖、关键词表里有的情况。

#[test]
fn every_keyword_in_the_table_is_recognised() {
    let stage_words = [
        "阶段",
        "批次",
        "模块",
        "里程碑",
        "stage",
        "phase",
        "milestone",
        "checkpoint",
    ];
    let pause_words = [
        "暂停",
        "停下来",
        "检查",
        "确认",
        "pause",
        "stop",
        "check",
        "confirm",
    ];
    for stage in stage_words {
        assert!(
            checkpoint_policy_from_objective(&format!("按{stage}推进，完成后暂停")).is_some(),
            "{stage} is a stage word"
        );
        assert!(
            checkpoint_policy_from_objective(&format!("Proceed by {stage}; pause to review."))
                .is_some(),
            "{stage} is a stage word in English"
        );
    }
    for pause in pause_words {
        assert!(
            checkpoint_policy_from_objective(&format!("分三个阶段推进，每段结束后{pause}"))
                .is_some(),
            "{pause} is a pause word"
        );
        assert!(
            checkpoint_policy_from_objective(&format!("Work in stages and {pause} to review."))
                .is_some(),
            "{pause} is a pause word in English"
        );
    }
}

#[test]
fn matching_ignores_the_case_of_english_words() {
    let policy = checkpoint_policy_from_objective("Work in STAGES, then PAUSE for review.")
        .expect("English keywords match in any case");
    assert!(policy.stage_boundary_pause);
}

#[test]
fn every_negation_word_in_the_table_cancels_a_nearby_pause_word() {
    for negation in ["不用", "不需要", "无需", "不必"] {
        assert!(
            checkpoint_policy_from_objective(&format!("分三个阶段推进，{negation}停下来确认"))
                .is_none(),
            "{negation} cancels the pause word"
        );
    }
    assert!(
        checkpoint_policy_from_objective("Work in stages; no need to stop for review.").is_none()
    );
    assert!(checkpoint_policy_from_objective("Work in stages; don't stop for review.").is_none());
}

#[test]
fn a_negation_only_cancels_a_pause_word_that_is_close_to_it() {
    // 否定词离“暂停”超过 8 个字符：这个“暂停”没有被否定。
    let far = "分三个阶段推进，不用变更任何现有接口与文档，全部完成后再暂停确认";
    assert!(
        checkpoint_policy_from_objective(far).is_some(),
        "the negation is too far from the pause word"
    );
    // 英文的窗口是 12 个字符。
    let far_english = "Work in stages. There is no need to touch the docs; stop to review.";
    assert!(
        checkpoint_policy_from_objective(far_english).is_some(),
        "the English negation is too far from the pause word"
    );
}

#[test]
fn a_later_affirmative_pause_request_is_not_cancelled_by_an_earlier_negation() {
    // 否定词只否定它附近的关键词，不延伸到同一分句里后面的关键词。后一个“暂停或检查”类
    // 关键词离否定词超出了窗口，所以目标文本里仍有一个没有被否定的关键词。
    assert!(
        checkpoint_policy_from_objective("分三个阶段推进，不用停下来检查但每个阶段完成后要确认")
            .is_some()
    );
    assert!(
        checkpoint_policy_from_objective(
            "Work in stages; don't stop to check but confirm at the end of each phase."
        )
        .is_some()
    );
}

#[test]
fn negation_words_match_in_any_case() {
    // 英文的否定词与关键词一样不区分大小写。
    assert!(
        checkpoint_policy_from_objective("Work in STAGES; Don't stop for confirmation.").is_none()
    );
    assert!(
        checkpoint_policy_from_objective("Work in STAGES; DON'T stop for confirmation.").is_none()
    );
}

#[test]
fn a_curly_apostrophe_in_a_negation_word_counts_the_same_as_a_straight_one() {
    // 输入法常常把撇号写成弯撇号（U+2019）。否定词里的弯撇号与直撇号按同一个字符处理。
    assert!(
        checkpoint_policy_from_objective("Work in STAGES; don\u{2019}t stop for confirmation.")
            .is_none()
    );
    assert!(
        checkpoint_policy_from_objective("Work in STAGES; Don\u{2019}t stop for confirmation.")
            .is_none()
    );
    assert!(
        checkpoint_policy_from_objective("Work in STAGES; DON\u{2019}T stop for confirmation.")
            .is_none()
    );
    // 弯撇号不影响窗口：否定词仍然紧挨着关键词。
    assert!(
        checkpoint_policy_from_objective("Work in STAGES; don\u{2019}t pause to confirm.")
            .is_none()
    );
    // 窗口的边界与直撇号时相同：否定词与关键词之间隔 12 个字符时被否定，隔 13 个字符时不被否定。
    // 两种撇号的 UTF-8 长度不同，这里确认距离仍然按字符数计算。
    let within = format!("Work in STAGES; don\u{2019}t {}stop", "x".repeat(11));
    assert!(checkpoint_policy_from_objective(&within).is_none());
    let beyond = format!("Work in STAGES; don\u{2019}t {}stop", "x".repeat(12));
    assert!(checkpoint_policy_from_objective(&beyond).is_some());
}

#[test]
fn a_negation_outside_the_window_of_every_pause_word_cancels_none() {
    // 否定词后面两个同类关键词都超出了窗口：两个都没有被否定。
    let beyond = format!("分三个阶段推进，不用{}停下来确认", "字".repeat(9));
    assert!(checkpoint_policy_from_objective(&beyond).is_some());
}

#[test]
fn the_negation_window_is_counted_from_the_end_of_the_negation_word() {
    // 距离从否定词的末尾算到关键词的开头。中间的文字用填充字符拼出来，个数由构造保证。
    // 中文窗口是 8 个字符：隔 8 个在被否定，隔 9 个不在。
    let within = format!("分三个阶段推进，不用{}停下来", "字".repeat(8));
    assert!(
        checkpoint_policy_from_objective(&within).is_none(),
        "a gap of 8 is within the window"
    );
    let beyond = format!("分三个阶段推进，不用{}停下来", "字".repeat(9));
    assert!(
        checkpoint_policy_from_objective(&beyond).is_some(),
        "a gap of 9 is outside the window"
    );

    // 英文窗口是 12 个字符。否定词与关键词之间有一个空格，所以填充 11 个字符时隔 12 个（被否定），
    // 填充 12 个时隔 13 个（不被否定）。
    let within = format!("Work in stages. No need to {}stop", "x".repeat(11));
    assert!(checkpoint_policy_from_objective(&within).is_none());
    let beyond = format!("Work in stages. No need to {}stop", "x".repeat(12));
    assert!(checkpoint_policy_from_objective(&beyond).is_some());
}

#[test]
fn a_negation_also_reaches_a_later_pause_word_that_is_still_inside_the_window() {
    // 否定词只按距离判断，不看分句标点。这里“确认”离“不用”的末尾正好 8 个字符
    // （“停下来检查，但要”），所以它也被算成否定的，尽管它在前一个分句之外、意思是肯定的。
    // 这是按距离判定的已知局限；更远的肯定请求见上一个测试。
    assert!(
        checkpoint_policy_from_objective("分三个阶段推进，不用停下来检查，但要确认结果").is_none()
    );
}

#[test]
fn a_negation_before_a_stage_word_does_not_matter() {
    // 否定只作用于它之后的“暂停或检查”类关键词，对“阶段”类关键词没有影响。两句话里否定词
    // 后面紧跟的都是别的内容，离后面的“暂停或检查”类关键词都超出了窗口（中文 10 个字符，
    // 英文 17 个字符），所以那个关键词没有被否定。
    assert!(
        checkpoint_policy_from_objective("分三个阶段推进，不用变更接口，每个阶段后确认结果")
            .is_some()
    );
    assert!(
        checkpoint_policy_from_objective(
            "Work in stages; no need to change the API, confirm at the end of each stage."
        )
        .is_some()
    );
}

#[test]
fn an_empty_objective_has_no_policy() {
    assert!(checkpoint_policy_from_objective("").is_none());
    assert!(checkpoint_policy_from_objective("   ").is_none());
}

#[test]
fn to_wire_maps_every_field_and_converts_numbers_to_f64() {
    use context_management_contracts::transcript::transcript::GoalCheckpointPolicy;
    let mut goal = sample_goal();
    goal.thread_id = "session-1".into();
    goal.goal_id = "goal-1".into();
    goal.objective = "迁移到 Y".into();
    goal.token_budget = Some(100_000);
    goal.checkpoint_policy = Some(GoalCheckpointPolicy {
        stage_boundary_pause: true,
        source: "objective".into(),
    });
    goal.tokens_used = 1_234;
    goal.time_used_seconds = 56;
    goal.turns_evaluated = 7;
    goal.consecutive_completion_rejections = Some(2);
    goal.consecutive_evaluation_failures = None;
    goal.latest_evaluation = Some(GoalLatestEvaluation {
        result: "needs_revision".into(),
        reason: "测试未通过".into(),
        evaluated_at: 1_700_000_000_000,
    });
    goal.created_at = 1_600_000_000_000;
    goal.updated_at = 1_700_000_000_000;

    let wire = to_wire(&goal);
    assert_eq!(wire.thread_id, "session-1");
    assert_eq!(wire.goal_id, "goal-1");
    assert_eq!(wire.objective, "迁移到 Y");
    assert_eq!(wire.token_budget, Some(100_000.0));
    assert_eq!(wire.tokens_used, 1_234.0);
    assert_eq!(wire.time_used_seconds, 56.0);
    assert_eq!(wire.turns_evaluated, 7.0);
    assert_eq!(wire.consecutive_completion_rejections, Some(2.0));
    assert_eq!(wire.consecutive_evaluation_failures, None);
    assert_eq!(wire.created_at, 1_600_000_000_000.0);
    assert_eq!(wire.updated_at, 1_700_000_000_000.0);
}

#[test]
fn to_wire_converts_the_status_the_policy_source_and_the_evaluation_result() {
    use context_management_contracts::transcript::transcript::GoalCheckpointPolicy;
    use core_wire::responses::session::{GoalLatestEvaluationResult, ThreadGoalValueStatus};

    let statuses = [
        (GoalStatus::Active, ThreadGoalValueStatus::Active),
        (GoalStatus::Paused, ThreadGoalValueStatus::Paused),
        (
            GoalStatus::BudgetLimited,
            ThreadGoalValueStatus::BudgetLimited,
        ),
        (GoalStatus::Complete, ThreadGoalValueStatus::Complete),
    ];
    for (status, expected) in statuses {
        let wire = to_wire(&sample_goal_with_status(status));
        assert_eq!(wire.status, expected, "{status:?} maps to its wire status");
    }

    let mut goal = sample_goal();
    goal.checkpoint_policy = Some(GoalCheckpointPolicy {
        stage_boundary_pause: true,
        source: "objective".into(),
    });
    goal.latest_evaluation = Some(GoalLatestEvaluation {
        result: "satisfied".into(),
        reason: "达成".into(),
        evaluated_at: 5,
    });
    let wire = to_wire(&goal);
    let policy = wire.checkpoint_policy.expect("the policy is carried over");
    assert!(policy.stage_boundary_pause);
    assert_eq!(
        serde_json::to_value(policy.source).expect("the source serializes"),
        serde_json::json!("objective"),
        "the source becomes the wire enum whose value is objective"
    );
    assert_eq!(
        wire.latest_evaluation
            .expect("the evaluation is carried over")
            .result,
        GoalLatestEvaluationResult::Satisfied
    );
}

#[test]
fn to_wire_maps_every_evaluation_result_and_leaves_unknown_results_out() {
    use context_management_contracts::transcript::transcript::GoalLatestEvaluation;
    use core_wire::responses::session::GoalLatestEvaluationResult;

    let results = [
        ("satisfied", Some(GoalLatestEvaluationResult::Satisfied)),
        (
            "needs_revision",
            Some(GoalLatestEvaluationResult::NeedsRevision),
        ),
        ("blocked", Some(GoalLatestEvaluationResult::Blocked)),
        ("failed", Some(GoalLatestEvaluationResult::Failed)),
        ("something-else", None),
    ];
    for (result, expected) in results {
        let mut goal = sample_goal();
        goal.latest_evaluation = Some(GoalLatestEvaluation {
            result: result.into(),
            reason: "理由".into(),
            evaluated_at: 5,
        });
        assert_eq!(
            to_wire(&goal)
                .latest_evaluation
                .map(|evaluation| evaluation.result),
            expected,
            "{result} maps to its wire result"
        );
    }
}

#[test]
fn a_goal_without_optional_fields_stays_without_them_on_the_wire() {
    let mut goal = sample_goal();
    goal.token_budget = None;
    goal.checkpoint_policy = None;
    goal.latest_evaluation = None;
    goal.consecutive_completion_rejections = None;
    goal.consecutive_evaluation_failures = None;
    let wire = to_wire(&goal);
    assert_eq!(wire.token_budget, None);
    assert!(wire.checkpoint_policy.is_none());
    assert!(wire.latest_evaluation.is_none());
    assert_eq!(wire.consecutive_completion_rejections, None);
    assert_eq!(wire.consecutive_evaluation_failures, None);
    // 本实现不使用 `continuation_prompt`，对外为空。
    assert_eq!(wire.continuation_prompt, None);
}

#[test]
fn the_wire_form_serializes_to_the_public_json_shape() {
    use context_management_contracts::transcript::transcript::GoalCheckpointPolicy;
    let mut goal = sample_goal();
    goal.status = GoalStatus::BudgetLimited;
    goal.checkpoint_policy = Some(GoalCheckpointPolicy {
        stage_boundary_pause: false,
        source: "objective".into(),
    });
    let json = serde_json::to_value(to_wire(&goal)).expect("the wire form serializes");
    assert_eq!(json["status"], serde_json::json!("budget_limited"));
    assert_eq!(json["tokenBudget"], serde_json::json!(1000.0));
    assert_eq!(json["tokensUsed"], serde_json::json!(0.0));
    assert_eq!(
        json["checkpointPolicy"],
        serde_json::json!({ "stageBoundaryPause": false, "source": "objective" })
    );
}
