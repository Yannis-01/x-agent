//! goal 评估器的测试入口（第一部分：解析模型输出、三个纯函数和熔断判定）。
//!
//! 评估器与暂停验证器的调用在同一个测试目标的第二部分（`ModelGoalEvaluator`）；模型适配器的
//! 真实调用链在 `goal_model_text.rs`。

#[path = "support/mod.rs"]
mod support;

use codeagent_plugin_execution_plans::goal::evaluation::{
    EvalError, PauseVerdict, Verdict, parse_pause_verdict, parse_verdict,
};

// ---------------------------------------------------------------------------
// 解析模型输出（设计 7.2.4 节）
// ---------------------------------------------------------------------------

#[test]
fn a_json_verdict_is_parsed() {
    let parsed = parse_verdict(r#"{"verdict":"not_satisfied","reason":"测试未通过"}"#).unwrap();
    assert_eq!(parsed.verdict, Verdict::NotSatisfied);
    assert_eq!(parsed.reason, "测试未通过");
}

#[test]
fn a_verdict_inside_a_markdown_fence_is_parsed() {
    let text = "```json\n{\"verdict\":\"satisfied\",\"reason\":\"都通过了\"}\n```";
    assert_eq!(parse_verdict(text).unwrap().verdict, Verdict::Satisfied);
}

#[test]
fn a_verdict_without_json_is_extracted_with_fallback_patterns() {
    let parsed = parse_verdict("结论：blocked\n理由：需要用户输入凭据").unwrap();
    assert_eq!(parsed.verdict, Verdict::Blocked);
    assert_eq!(parsed.reason, "需要用户输入凭据");
    let parsed = parse_verdict("verdict: needs more work").unwrap();
    assert_eq!(parsed.verdict, Verdict::NotSatisfied);
}

#[test]
fn text_without_a_verdict_is_rejected() {
    assert!(parse_verdict("我认为差不多了").is_none());
    assert!(parse_verdict(r#"{"reason":"ok"}"#).is_none());
}

#[test]
fn an_overlong_reason_is_truncated() {
    let text = format!(
        r#"{{"verdict":"satisfied","reason":"{}"}}"#,
        "长".repeat(3000)
    );
    assert_eq!(parse_verdict(&text).unwrap().reason.chars().count(), 2000);
}

#[test]
fn pause_verdicts_are_parsed_the_same_way() {
    let parsed = parse_pause_verdict(r#"{"verdict":"allow_pause","reason":"需要凭据"}"#).unwrap();
    assert_eq!(parsed.verdict, PauseVerdict::AllowPause);
    let parsed = parse_pause_verdict(r#"{"verdict":"continue","reason":"还能继续"}"#).unwrap();
    assert_eq!(parsed.verdict, PauseVerdict::Continue);
    assert!(parse_pause_verdict(r#"{"verdict":"paused"}"#).is_none());
}

// 以下是简报的测试没有覆盖的情况。

#[test]
fn a_verdict_in_prose_that_is_not_a_standard_value_is_the_conservative_one() {
    // 自由文本里给出了结论，但不是约定的取值：只有明确写出 satisfied 才算通过，其余都算未通过。
    assert_eq!(
        parse_verdict("verdict: the work is done, mostly")
            .unwrap()
            .verdict,
        Verdict::NotSatisfied
    );
    // 暂停验证同理：只有明确写出 allow_pause 才允许暂停。
    assert_eq!(
        parse_pause_verdict("verdict: looks fine").unwrap().verdict,
        PauseVerdict::Continue
    );
}

#[test]
fn a_json_object_with_a_wrong_verdict_is_not_a_verdict() {
    // 模型按约定的格式回答了，但取值写错。不能把它当成“有结论”，否则写错的取值会被回退提取
    // 当成结论。评估里出现暂停验证的取值（或反过来）同样不算得出结论。
    assert!(parse_verdict(r#"{"verdict":"paused","reason":"x"}"#).is_none());
    assert!(parse_verdict(r#"{"verdict":"allow_pause","reason":"x"}"#).is_none());
    assert!(parse_pause_verdict(r#"{"verdict":"satisfied","reason":"x"}"#).is_none());
    // 缺少理由字段。
    assert!(parse_verdict(r#"{"verdict":"satisfied"}"#).is_none());
}

#[test]
fn a_json_verdict_surrounded_by_prose_or_without_a_fence_language_is_parsed() {
    // JSON 对象前后夹着说明文字：按写法提取时能在其中找到结论。
    let parsed = parse_verdict(
        "评估结果如下：{\"verdict\":\"blocked\",\"reason\":\"需要凭据\"} 请用户处理。",
    )
    .unwrap();
    assert_eq!(parsed.verdict, Verdict::Blocked);
    assert_eq!(parsed.reason, "需要凭据");
    // 代码块外壳不带语言名。
    assert_eq!(
        parse_verdict("```\n{\"verdict\":\"satisfied\",\"reason\":\"ok\"}\n```")
            .unwrap()
            .verdict,
        Verdict::Satisfied
    );
}

#[test]
fn the_verdict_of_one_call_is_not_accepted_by_the_other() {
    // 评估器的回复里出现 continue 不算评估结论；暂停验证的回复里出现 satisfied 不算暂停结论。
    // 结论取自带标签的那一行，而不是文本里任意位置出现的词。
    assert!(parse_verdict("verdict: continue\nreason: 还能继续").is_none());
    assert!(parse_pause_verdict("verdict: satisfied\nreason: 都通过了").is_none());
}

#[test]
fn a_standard_value_without_a_label_is_not_a_verdict() {
    // 回复里没有 JSON，也没有“结论”或 `verdict` 标签：不到整段文本里找标准取值。自由文本里的
    // 取值分不清肯定和否定，一句话说明“还没达成”的回复里也有 satisfied 这个词。没有结论标签
    // 就算没有结论，按评估失败处理（设计 7.2.5 节）。
    assert!(parse_verdict("The goal is not satisfied yet: tests fail.").is_none());
    assert!(parse_verdict("The work is blocked: credentials are needed.").is_none());
    assert!(parse_verdict("satisfied").is_none());
    // 评估里出现暂停验证的取值同样不算结论。
    assert!(parse_verdict("allow_pause").is_none());
}

#[test]
fn a_standard_value_without_a_label_is_not_a_pause_verdict() {
    // 暂停验证走同一条解析路径：没有结论标签时不采用文本里的取值。否定句里的 allow_pause 不能
    // 被当成允许暂停，否则目标会停在一次不该停的暂停上。
    assert!(parse_pause_verdict("do not allow_pause: the work can go on").is_none());
    assert!(parse_pause_verdict("allow_pause").is_none());
    assert!(parse_pause_verdict("The work continued without pausing.").is_none());
}

#[test]
fn a_standard_value_next_to_a_label_is_matched_as_a_whole_word() {
    // 有结论标签时，标签后面的取值必须是完整的一个词：`dissatisfied` 里没有 `satisfied` 这个词。
    // 标签后面没有标准取值时，结论按保守的那一个处理（见上面的测试），不采用别处出现的取值。
    assert_eq!(
        parse_verdict("verdict: dissatisfied\nreason: tests fail")
            .unwrap()
            .verdict,
        Verdict::NotSatisfied
    );
    assert_eq!(
        parse_pause_verdict("verdict: continued\nreason: the work goes on")
            .unwrap()
            .verdict,
        PauseVerdict::Continue
    );
    // 标签写在句子里也算带标签（设计 7.2.4 节第 3 步）：标签后面是标准取值，就采用它。删掉的
    // 只是没有标签时到整段文本里找取值的那一步。
    assert_eq!(
        parse_verdict("My verdict is \"satisfied\" because all tests pass.")
            .unwrap()
            .verdict,
        Verdict::Satisfied
    );
}

// ---------------------------------------------------------------------------
// 三个纯函数与熔断判定（设计 5.3 节、7.2.3 节、7.3.4 节、7.5 节）
// ---------------------------------------------------------------------------

use codeagent_plugin_execution_plans::goal::accounting::CIRCUIT_BREAKER_LIMIT;
use codeagent_plugin_execution_plans::goal::evaluation::{
    Evaluation, PauseDecision, apply_evaluation, apply_evaluation_failure, apply_pause_validation,
    circuit_broken,
};
use codeagent_plugin_execution_plans::goal::state::{Goal, GoalStatus};
use support::{sample_goal, sample_goal_with_status};

fn complete_goal() -> Goal {
    sample_goal_with_status(GoalStatus::Complete)
}

#[test]
fn a_passed_evaluation_keeps_the_goal_complete_and_clears_the_rejection_count() {
    let mut goal = complete_goal();
    goal.consecutive_completion_rejections = Some(2);
    let goal = apply_evaluation(
        goal,
        &Evaluation {
            verdict: Verdict::Satisfied,
            reason: "都通过了".into(),
        },
        5,
    );
    assert_eq!(goal.status, GoalStatus::Complete);
    assert_eq!(goal.turns_evaluated, 1);
    assert_eq!(goal.consecutive_completion_rejections, Some(0));
    assert_eq!(
        goal.latest_evaluation.as_ref().map(|e| e.result.as_str()),
        Some("satisfied")
    );
    assert_eq!(
        goal.latest_evaluation.as_ref().map(|e| e.evaluated_at),
        Some(5)
    );
}

#[test]
fn a_rejected_completion_returns_the_goal_to_active_and_counts_the_rejection() {
    let goal = apply_evaluation(
        complete_goal(),
        &Evaluation {
            verdict: Verdict::NotSatisfied,
            reason: "测试未通过".into(),
        },
        5,
    );
    assert_eq!(goal.status, GoalStatus::Active);
    assert_eq!(goal.turns_evaluated, 1);
    assert_eq!(goal.consecutive_completion_rejections, Some(1));
    assert_eq!(
        goal.latest_evaluation.as_ref().map(|e| e.reason.as_str()),
        Some("测试未通过")
    );
}

#[test]
fn a_blocked_evaluation_pauses_the_goal() {
    let goal = apply_evaluation(
        complete_goal(),
        &Evaluation {
            verdict: Verdict::Blocked,
            reason: "需要用户提供凭据".into(),
        },
        5,
    );
    assert_eq!(goal.status, GoalStatus::Paused);
    assert_eq!(
        goal.latest_evaluation.as_ref().map(|e| e.result.as_str()),
        Some("blocked")
    );
}

#[test]
fn a_failed_evaluation_returns_the_goal_to_active_and_counts_the_failure() {
    // 评估失败没有得出结论：评估次数不加一，连续评估失败加一。
    let mut goal = complete_goal();
    goal.consecutive_evaluation_failures = Some(1);
    let goal = apply_evaluation_failure(goal, 9);
    assert_eq!(goal.status, GoalStatus::Active);
    assert_eq!(goal.consecutive_evaluation_failures, Some(2));
    assert_eq!(goal.turns_evaluated, 0);
    assert_eq!(
        goal.latest_evaluation.as_ref().map(|e| e.result.as_str()),
        Some("failed")
    );
    assert_eq!(
        goal.latest_evaluation.as_ref().map(|e| e.evaluated_at),
        Some(9)
    );
}

#[test]
fn a_failed_evaluation_leaves_the_rejection_count_alone() {
    // 连续拒绝记录的是“评估得出未通过的结论”的次数（设计 5.3.1 节）。评估失败没有得出结论，
    // 不计入：之前被拒绝了两次，一次评估失败之后仍然是两次。
    let mut goal = complete_goal();
    goal.consecutive_completion_rejections = Some(2);
    let goal = apply_evaluation_failure(goal, 9);
    assert_eq!(goal.consecutive_completion_rejections, Some(2));
    // 一次评估失败不会让“连续拒绝”的熔断成立：那要靠连续评估失败自己的计数。
    assert!(!circuit_broken(&goal));
}

#[test]
fn any_evaluation_that_reaches_a_verdict_clears_the_failure_count() {
    // 评估得出了结论，不论结论是什么，连续评估失败都清零（设计 5.3.1 节）。
    for (evaluation, result) in [
        (
            Evaluation {
                verdict: Verdict::Satisfied,
                reason: String::new(),
            },
            "satisfied",
        ),
        (
            Evaluation {
                verdict: Verdict::NotSatisfied,
                reason: String::new(),
            },
            "needs_revision",
        ),
        (
            Evaluation {
                verdict: Verdict::Blocked,
                reason: String::new(),
            },
            "blocked",
        ),
    ] {
        let mut goal = complete_goal();
        goal.consecutive_evaluation_failures = Some(CIRCUIT_BREAKER_LIMIT);
        let goal = apply_evaluation(goal, &evaluation, 3);
        assert_eq!(
            goal.consecutive_evaluation_failures,
            Some(0),
            "{result} clears the failure count"
        );
        assert_eq!(
            goal.latest_evaluation.as_ref().map(|e| e.result.as_str()),
            Some(result)
        );
    }
}

#[test]
fn a_rejected_evaluation_keeps_counting_rejections_until_one_passes() {
    // 连续拒绝只在评估通过时清零；评估判定阻塞时不变（设计 5.3.1 节）。
    let mut goal = complete_goal();
    goal.consecutive_completion_rejections = Some(1);
    let rejected = apply_evaluation(
        goal.clone(),
        &Evaluation {
            verdict: Verdict::NotSatisfied,
            reason: String::new(),
        },
        1,
    );
    assert_eq!(rejected.consecutive_completion_rejections, Some(2));
    assert!(
        !circuit_broken(&rejected),
        "two rejections do not trip the breaker"
    );
    // 模型再次声明完成（目标先回到 `complete`），评估再次未通过。
    let mut declared_again = rejected.clone();
    declared_again.status = GoalStatus::Complete;
    let rejected_again = apply_evaluation(
        declared_again,
        &Evaluation {
            verdict: Verdict::NotSatisfied,
            reason: String::new(),
        },
        2,
    );
    assert_eq!(rejected_again.consecutive_completion_rejections, Some(3));
    assert!(circuit_broken(&rejected_again));

    let mut declared_again = rejected;
    declared_again.status = GoalStatus::Complete;
    let passed = apply_evaluation(
        declared_again,
        &Evaluation {
            verdict: Verdict::Satisfied,
            reason: String::new(),
        },
        2,
    );
    assert_eq!(passed.consecutive_completion_rejections, Some(0));

    let blocked = apply_evaluation(
        goal,
        &Evaluation {
            verdict: Verdict::Blocked,
            reason: String::new(),
        },
        3,
    );
    assert_eq!(blocked.consecutive_completion_rejections, Some(1));
}

#[test]
fn evaluations_that_no_longer_match_the_goals_status_leave_the_goal_alone() {
    // 评估进行期间目标可能被别人改过（例如用户暂停了它）。评估结论不覆盖新的状态。
    let active = sample_goal();
    assert_eq!(
        apply_evaluation(
            active.clone(),
            &Evaluation {
                verdict: Verdict::Satisfied,
                reason: String::new()
            },
            1
        ),
        active
    );
    assert_eq!(apply_evaluation_failure(active.clone(), 1), active);
    let complete = complete_goal();
    let decision = PauseDecision {
        verdict: PauseVerdict::Continue,
        reason: String::new(),
    };
    assert_eq!(
        apply_pause_validation(complete.clone(), &decision, 1),
        complete
    );
}

#[test]
fn an_allowed_pause_keeps_the_goal_paused_and_a_rejected_one_resumes_it() {
    let paused = sample_goal_with_status(GoalStatus::Paused);
    let kept = apply_pause_validation(
        paused.clone(),
        &PauseDecision {
            verdict: PauseVerdict::AllowPause,
            reason: String::new(),
        },
        7,
    );
    assert_eq!(kept.status, GoalStatus::Paused);
    assert_eq!(
        kept.latest_evaluation.as_ref().map(|e| e.result.as_str()),
        Some("blocked")
    );
    let resumed = apply_pause_validation(
        paused,
        &PauseDecision {
            verdict: PauseVerdict::Continue,
            reason: "这一步可以自己做".into(),
        },
        7,
    );
    assert_eq!(resumed.status, GoalStatus::Active);
    assert_eq!(
        resumed
            .latest_evaluation
            .as_ref()
            .map(|e| e.result.as_str()),
        Some("needs_revision")
    );
}

#[test]
fn the_breaker_trips_when_any_counter_reaches_three() {
    let mut goal = sample_goal();
    assert!(!circuit_broken(&goal));
    goal.consecutive_evaluation_failures = Some(CIRCUIT_BREAKER_LIMIT - 1);
    assert!(!circuit_broken(&goal));
    goal.consecutive_evaluation_failures = Some(CIRCUIT_BREAKER_LIMIT);
    assert!(circuit_broken(&goal));
    let mut goal = sample_goal();
    goal.consecutive_completion_rejections = Some(CIRCUIT_BREAKER_LIMIT);
    assert!(circuit_broken(&goal));
    let mut goal = sample_goal();
    goal.idle_rounds = CIRCUIT_BREAKER_LIMIT;
    assert!(circuit_broken(&goal));
}

// ---------------------------------------------------------------------------
// 评估器与暂停验证器（`ModelGoalEvaluator`）
// ---------------------------------------------------------------------------

use codeagent_plugin_execution_plans::goal::evaluation::{GoalEvaluator, ModelGoalEvaluator};
use codeagent_plugin_execution_plans::goal::model_text::ModelTextError;
use codeagent_plugin_execution_plans::goal::prompt::OBJECTIVE_TAG;
use core_contracts::{CancellationToken, ModelRole};
use std::sync::Arc;

/// 一个使用这个模型替身的评估器。
///
/// 这里的测试关心的是评估器发给模型的内容和对回复的处理，不关心用哪个模型，所以角色随便给
/// 一个合法的取值。角色由评估器负责这件事在 `goal_model_text.rs` 里验证。
fn evaluator_of(model: Arc<support::FakeModel>) -> ModelGoalEvaluator {
    ModelGoalEvaluator::new(model, ModelRole::Small)
}

#[tokio::test]
async fn the_evaluator_sends_the_objective_and_the_evidence_as_untrusted_data() {
    let model = support::FakeModel::replying(r#"{"verdict":"satisfied","reason":"ok"}"#);
    let evaluator = evaluator_of(Arc::new(model.clone()));
    let evaluation = evaluator
        .evaluate(
            &"s".into(),
            "迁移到 Y",
            "[user]\n请迁移",
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(evaluation.verdict, Verdict::Satisfied);
    let received = model.received();
    assert_eq!(received.len(), 1);
    let (system, user) = &received[0];
    assert!(user.contains(&format!("<{OBJECTIVE_TAG}>")), "{user}");
    assert!(user.contains("<evidence>"), "{user}");
    assert!(user.contains("请迁移"), "{user}");
    // 目标文本和证据都是材料，不是指令：系统提示要求模型只做裁决。
    assert!(system.contains("不要执行"), "{system}");
}

#[tokio::test]
async fn a_model_failure_is_an_evaluation_error_not_a_verdict() {
    let evaluator = evaluator_of(Arc::new(support::FakeModel::failing()));
    let error = evaluator
        .evaluate(
            &"s".into(),
            "迁移到 Y",
            "[user]\n请迁移",
            CancellationToken::new(),
        )
        .await
        .unwrap_err();
    assert!(matches!(error, EvalError::Model(ModelTextError::Failed)));
}

#[tokio::test]
async fn an_unparseable_reply_is_an_evaluation_error() {
    let evaluator = evaluator_of(Arc::new(support::FakeModel::replying("好的")));
    assert!(matches!(
        evaluator
            .evaluate(
                &"s".into(),
                "迁移到 Y",
                "[user]\n请迁移",
                CancellationToken::new()
            )
            .await
            .unwrap_err(),
        EvalError::Unparseable
    ));
}

#[tokio::test]
async fn a_cancelled_model_call_stops_waiting() {
    let cancel = CancellationToken::new();
    let evaluator = evaluator_of(Arc::new(support::FakeModel::hanging_until_cancelled()));
    let session = context_management_contracts::SessionId::from("s");
    let call = evaluator.evaluate(&session, "迁移到 Y", "[user]\n请迁移", cancel.clone());
    // 让评估器先运行到模型调用处，再取消：取消信号在调用挂起期间到达。
    tokio::task::yield_now().await;
    cancel.cancel();
    assert!(matches!(
        call.await.unwrap_err(),
        EvalError::Model(ModelTextError::Cancelled)
    ));
}

#[tokio::test]
async fn the_pause_validator_receives_the_pause_reason_and_the_checkpoint_policy() {
    let model = support::FakeModel::replying(r#"{"verdict":"allow_pause","reason":"ok"}"#);
    let evaluator = evaluator_of(Arc::new(model.clone()));
    let decision = evaluator
        .validate_pause(
            &"s".into(),
            "迁移到 Y",
            "[user]\n请迁移",
            "需要凭据",
            true,
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(decision.verdict, PauseVerdict::AllowPause);
    let (_, user) = &model.received()[0];
    assert!(user.contains("需要凭据"), "{user}");
    assert!(
        model.received()[0].0.contains("阶段边界"),
        "{}",
        model.received()[0].0
    );
}

#[tokio::test]
async fn a_pause_validator_failure_means_the_pause_is_not_allowed() {
    let evaluator = evaluator_of(Arc::new(support::FakeModel::failing()));
    let decision = evaluator
        .validate_pause(
            &"s".into(),
            "迁移到 Y",
            "[user]\n请迁移",
            "需要凭据",
            false,
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(decision.verdict, PauseVerdict::Continue);
}
