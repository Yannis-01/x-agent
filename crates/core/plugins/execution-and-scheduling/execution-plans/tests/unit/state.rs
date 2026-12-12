use codeagent_plugin_execution_plans::goal::state::{
    Goal, GoalAction, GoalStatus, GoalTransition, Rejection, transition,
};

#[path = "../support/mod.rs"]
mod support;
use support::{sample_goal, sample_goal_with_status};

#[test]
fn create_requires_no_unfinished_goal() {
    assert!(matches!(
        transition(
            None,
            GoalAction::Create {
                objective: "x".into(),
                token_budget: None,
                checkpoint_policy: None
            }
        ),
        GoalTransition::Applied(Some(_))
    ));
    let goal = sample_goal();
    assert_eq!(
        transition(
            Some(&goal),
            GoalAction::Create {
                objective: "x".into(),
                token_budget: None,
                checkpoint_policy: None
            }
        ),
        GoalTransition::Rejected(Rejection::UnfinishedGoalExists)
    );
}

#[test]
fn pause_resume_and_interrupt_follow_the_state_table() {
    let goal = sample_goal();
    let GoalTransition::Applied(Some(paused)) = transition(Some(&goal), GoalAction::Pause) else {
        panic!("pausing an active goal must succeed");
    };
    assert_eq!(paused.status, GoalStatus::Paused);
    assert_eq!(paused.revision, 2);
    assert_eq!(
        transition(Some(&paused), GoalAction::Pause),
        GoalTransition::Rejected(Rejection::NotActive)
    );
    let GoalTransition::Applied(Some(resumed)) = transition(Some(&paused), GoalAction::Resume)
    else {
        panic!("resuming a paused goal must succeed");
    };
    assert_eq!(resumed.status, GoalStatus::Active);
    let GoalTransition::Applied(Some(interrupted)) =
        transition(Some(&goal), GoalAction::Interrupted)
    else {
        panic!("an interrupt pauses an active goal");
    };
    assert_eq!(interrupted.status, GoalStatus::Paused);
}

#[test]
fn a_run_that_failed_or_stopped_pauses_the_goal() {
    let goal = sample_goal();
    let GoalTransition::Applied(Some(paused)) =
        transition(Some(&goal), GoalAction::RunFailedOrStopped)
    else {
        panic!("a failed run pauses the goal");
    };
    assert_eq!(paused.status, GoalStatus::Paused);
}

#[test]
fn evaluation_results_move_the_goal_between_active_complete_and_paused() {
    let goal = sample_goal();
    let complete = transition(Some(&goal), GoalAction::DeclareComplete);
    let GoalTransition::Applied(Some(complete)) = complete else {
        panic!("declaring completion succeeds")
    };
    assert_eq!(complete.status, GoalStatus::Complete);
    let GoalTransition::Applied(Some(back)) =
        transition(Some(&complete), GoalAction::EvaluationFailed)
    else {
        panic!("a rejected evaluation returns the goal to active");
    };
    assert_eq!(back.status, GoalStatus::Active);
    assert_eq!(back.consecutive_completion_rejections, Some(1));
    let GoalTransition::Applied(Some(blocked)) =
        transition(Some(&complete), GoalAction::EvaluationBlocked)
    else {
        panic!("a blocked evaluation pauses the goal");
    };
    assert_eq!(blocked.status, GoalStatus::Paused);
    let GoalTransition::Applied(Some(done)) =
        transition(Some(&complete), GoalAction::EvaluationPassed)
    else {
        panic!("a passed evaluation keeps the goal complete");
    };
    assert_eq!(done.status, GoalStatus::Complete);
}

#[test]
fn every_write_bumps_the_revision() {
    let goal = sample_goal();
    for action in [
        GoalAction::Pause,
        GoalAction::RunFailedOrStopped,
        GoalAction::Interrupted,
    ] {
        let GoalTransition::Applied(Some(next)) = transition(Some(&goal), action) else {
            continue;
        };
        assert_eq!(next.revision, goal.revision + 1);
    }
}

#[test]
fn resuming_a_budget_limited_goal_requires_a_raised_or_cleared_budget() {
    let mut limited = sample_goal();
    limited.status = GoalStatus::BudgetLimited;
    // 预算触顶的目标，已用 token 不少于预算。
    limited.tokens_used = 1_000;
    // 预算没有提高：仍然触顶，恢复没有意义。
    assert_eq!(
        transition(Some(&limited), GoalAction::Resume),
        GoalTransition::Rejected(Rejection::BudgetNotRaised)
    );
    // 预算提高到已用 token 以上后可以恢复。
    let mut raised = limited.clone();
    raised.token_budget = Some(2_000);
    assert!(matches!(
        transition(Some(&raised), GoalAction::Resume),
        GoalTransition::Applied(Some(_))
    ));
    // 清除预算后可以恢复；恢复时两个连续计数清零。
    let mut unlimited = limited.clone();
    unlimited.token_budget = None;
    let GoalTransition::Applied(Some(resumed)) = transition(Some(&unlimited), GoalAction::Resume)
    else {
        panic!("clearing the budget lets the goal resume");
    };
    assert_eq!(resumed.status, GoalStatus::Active);
    assert_eq!(resumed.consecutive_evaluation_failures, Some(0));
}

#[test]
fn a_model_pause_request_needs_a_reason() {
    let goal = sample_goal();
    assert_eq!(
        transition(
            Some(&goal),
            GoalAction::RequestPause {
                reason: "  ".into()
            }
        ),
        GoalTransition::Rejected(Rejection::MissingPauseReason)
    );
    let GoalTransition::Applied(Some(paused)) = transition(
        Some(&goal),
        GoalAction::RequestPause {
            reason: "需要凭据".into(),
        },
    ) else {
        panic!("a pause request with a reason pauses the goal");
    };
    assert_eq!(paused.status, GoalStatus::Paused);
    assert_eq!(paused.pause_reason.as_deref(), Some("需要凭据"));
}

#[test]
fn a_pause_request_is_only_valid_for_an_active_goal() {
    let mut paused = sample_goal();
    paused.status = GoalStatus::Paused;
    assert_eq!(
        transition(
            Some(&paused),
            GoalAction::RequestPause {
                reason: "再次暂停".into()
            }
        ),
        GoalTransition::Rejected(Rejection::NotActive)
    );
}

#[test]
fn replacing_a_goal_clears_every_counter() {
    let mut goal = sample_goal();
    goal.turns_evaluated = 4;
    goal.consecutive_completion_rejections = Some(2);
    goal.consecutive_evaluation_failures = Some(1);
    goal.idle_rounds = 2;
    goal.time_used_seconds = 90;
    let GoalTransition::Applied(Some(replaced)) = transition(
        Some(&goal),
        GoalAction::Replace {
            objective: "新目标".into(),
            token_budget: None,
            checkpoint_policy: None,
        },
    ) else {
        panic!("replacing an unfinished goal succeeds");
    };
    assert_eq!(replaced.turns_evaluated, 0);
    assert_eq!(replaced.consecutive_completion_rejections, Some(0));
    assert_eq!(replaced.consecutive_evaluation_failures, Some(0));
    assert_eq!(replaced.idle_rounds, 0);
    assert_eq!(replaced.time_used_seconds, 0);
}

#[test]
fn replace_is_allowed_for_every_unfinished_status() {
    let goal = sample_goal();
    for status in [
        GoalStatus::Active,
        GoalStatus::Paused,
        GoalStatus::BudgetLimited,
    ] {
        let mut current = goal.clone();
        current.status = status;
        current.goal_id = "g1".into();
        let GoalTransition::Applied(Some(replaced)) = transition(
            Some(&current),
            GoalAction::Replace {
                objective: "新目标".into(),
                token_budget: None,
                checkpoint_policy: None,
            },
        ) else {
            panic!("replacing a {status:?} goal must succeed");
        };
        assert_eq!(replaced.status, GoalStatus::Active);
        assert_eq!(replaced.objective, "新目标");
        assert_ne!(replaced.goal_id, "g1");
        assert_eq!(replaced.tokens_used, 0);
        assert_eq!(replaced.consecutive_completion_rejections, Some(0));
    }
}

#[test]
fn clearing_removes_the_goal() {
    let goal = sample_goal();
    assert_eq!(
        transition(Some(&goal), GoalAction::Clear),
        GoalTransition::Applied(None)
    );
}

#[test]
fn empty_or_overlong_objectives_are_rejected() {
    assert_eq!(
        transition(
            None,
            GoalAction::Create {
                objective: "  ".into(),
                token_budget: None,
                checkpoint_policy: None
            }
        ),
        GoalTransition::Rejected(Rejection::EmptyObjective)
    );
    let long = "a".repeat(4001);
    assert_eq!(
        transition(
            None,
            GoalAction::Create {
                objective: long,
                token_budget: None,
                checkpoint_policy: None
            }
        ),
        GoalTransition::Rejected(Rejection::ObjectiveTooLong)
    );
}

// 以下是简报里的测试没有覆盖、但状态表里有的行。

#[test]
fn creating_a_goal_after_a_completed_one_starts_a_fresh_goal() {
    let mut complete = sample_goal_with_status(GoalStatus::Complete);
    complete.turns_evaluated = 7;
    complete.tokens_used = 500;
    let GoalTransition::Applied(Some(created)) = transition(
        Some(&complete),
        GoalAction::Create {
            objective: "x".into(),
            token_budget: Some(50),
            checkpoint_policy: None,
        },
    ) else {
        panic!("a completed goal does not block a new one");
    };
    assert_eq!(created.status, GoalStatus::Active);
    assert_eq!(created.objective, "x");
    assert_eq!(created.token_budget, Some(50));
    assert_eq!(created.turns_evaluated, 0, "counters start from zero");
    assert_eq!(created.tokens_used, 0, "usage starts from zero");
    assert_eq!(created.revision, 1);
    assert_ne!(
        created.goal_id, complete.goal_id,
        "a new goal gets a new id"
    );
}

#[test]
fn a_created_goal_gets_a_unique_id_and_keeps_the_thread() {
    let create = || GoalAction::Create {
        objective: "x".into(),
        token_budget: None,
        checkpoint_policy: None,
    };
    let GoalTransition::Applied(Some(first)) = transition(None, create()) else {
        panic!("creating works")
    };
    let GoalTransition::Applied(Some(second)) = transition(None, create()) else {
        panic!("creating works")
    };
    assert_ne!(first.goal_id, second.goal_id, "each goal has its own id");
    assert_eq!(first.created_at, 0, "the caller fills in the timestamps");
    assert_eq!(first.updated_at, 0, "the caller fills in the timestamps");

    let existing = sample_goal();
    let GoalTransition::Applied(Some(after)) = transition(
        Some(&existing),
        GoalAction::Replace {
            objective: "y".into(),
            token_budget: None,
            checkpoint_policy: None,
        },
    ) else {
        panic!("replacing works");
    };
    assert_eq!(
        after.thread_id, existing.thread_id,
        "a replacement stays in the same session"
    );
}

#[test]
fn replacing_a_goal_clears_usage_and_the_latest_evaluation() {
    use context_management_contracts::transcript::transcript::GoalLatestEvaluation;
    let mut goal = sample_goal_with_status(GoalStatus::Paused);
    goal.tokens_used = 800;
    goal.latest_evaluation = Some(GoalLatestEvaluation {
        result: "needs_revision".into(),
        reason: "测试未通过".into(),
        evaluated_at: 9,
    });
    goal.pause_reason = Some("旧理由".into());
    let GoalTransition::Applied(Some(replaced)) = transition(
        Some(&goal),
        GoalAction::Replace {
            objective: "新目标".into(),
            token_budget: Some(10),
            checkpoint_policy: None,
        },
    ) else {
        panic!("replacing a paused goal succeeds");
    };
    assert_eq!(replaced.tokens_used, 0);
    assert!(replaced.latest_evaluation.is_none());
    assert_eq!(replaced.pause_reason, None);
    assert_eq!(replaced.token_budget, Some(10));
    assert_eq!(replaced.revision, 1, "a replaced goal is a new record");
}

#[test]
fn replacing_without_a_goal_or_with_an_invalid_objective_is_rejected() {
    let replace = |objective: &str| GoalAction::Replace {
        objective: objective.to_owned(),
        token_budget: None,
        checkpoint_policy: None,
    };
    assert_eq!(
        transition(None, replace("新目标")),
        GoalTransition::Rejected(Rejection::NoGoal)
    );
    let goal = sample_goal();
    assert_eq!(
        transition(Some(&goal), replace("  ")),
        GoalTransition::Rejected(Rejection::EmptyObjective)
    );
}

#[test]
fn replacing_a_completed_goal_is_rejected_as_already_complete() {
    // 已完成的目标没有可替换的内容：这时应当新建。拒绝理由要说明是“已经完成”，不是“未完成”。
    let complete = sample_goal_with_status(GoalStatus::Complete);
    let replace = || GoalAction::Replace {
        objective: "新目标".into(),
        token_budget: None,
        checkpoint_policy: None,
    };
    assert_eq!(
        transition(Some(&complete), replace()),
        GoalTransition::Rejected(Rejection::AlreadyComplete)
    );
    // 目标文本不合规时也是同样的理由：目标的状态先于文本被检查。
    let invalid = GoalAction::Replace {
        objective: "  ".into(),
        token_budget: None,
        checkpoint_policy: None,
    };
    assert_eq!(
        transition(Some(&complete), invalid),
        GoalTransition::Rejected(Rejection::AlreadyComplete)
    );
}

#[test]
fn actions_that_need_a_goal_are_rejected_when_there_is_none() {
    for action in [
        GoalAction::Pause,
        GoalAction::Resume,
        GoalAction::DeclareComplete,
        GoalAction::EvaluationPassed,
        GoalAction::EvaluationFailed,
        GoalAction::EvaluationBlocked,
        GoalAction::RequestPause { reason: "r".into() },
        GoalAction::PauseAccepted,
        GoalAction::PauseRejected,
        GoalAction::BudgetReached,
        GoalAction::CircuitBroken,
        GoalAction::Interrupted,
        GoalAction::RunFailedOrStopped,
        GoalAction::Clear,
    ] {
        assert_eq!(
            transition(None, action.clone()),
            GoalTransition::Rejected(Rejection::NoGoal),
            "{action:?} needs a goal"
        );
    }
}

#[test]
fn resuming_a_goal_that_is_not_paused_or_budget_limited_is_rejected() {
    for status in [GoalStatus::Active, GoalStatus::Complete] {
        let goal = sample_goal_with_status(status);
        assert_eq!(
            transition(Some(&goal), GoalAction::Resume),
            GoalTransition::Rejected(Rejection::NotPaused),
            "a {status:?} goal cannot be resumed"
        );
    }
}

#[test]
fn resuming_clears_the_rejection_counter_and_the_pause_reason() {
    let mut paused = sample_goal_with_status(GoalStatus::Paused);
    paused.consecutive_completion_rejections = Some(3);
    paused.consecutive_evaluation_failures = Some(2);
    paused.pause_reason = Some("需要凭据".into());
    let GoalTransition::Applied(Some(resumed)) = transition(Some(&paused), GoalAction::Resume)
    else {
        panic!("resuming a paused goal succeeds");
    };
    assert_eq!(resumed.consecutive_completion_rejections, Some(0));
    assert_eq!(resumed.consecutive_evaluation_failures, Some(0));
    assert_eq!(resumed.pause_reason, None);
}

#[test]
fn evaluation_results_are_only_valid_for_a_declared_completion() {
    for action in [GoalAction::EvaluationPassed, GoalAction::EvaluationFailed] {
        for status in [
            GoalStatus::Active,
            GoalStatus::Paused,
            GoalStatus::BudgetLimited,
        ] {
            let goal = sample_goal_with_status(status);
            assert_eq!(
                transition(Some(&goal), action.clone()),
                GoalTransition::Rejected(Rejection::NotComplete),
                "{action:?} needs a complete goal, not {status:?}"
            );
        }
        assert_eq!(
            transition(None, action.clone()),
            GoalTransition::Rejected(Rejection::NoGoal),
            "{action:?} needs a goal"
        );
    }
}

#[test]
fn a_passed_evaluation_clears_the_rejection_counter() {
    let mut complete = sample_goal_with_status(GoalStatus::Complete);
    complete.consecutive_completion_rejections = Some(2);
    let GoalTransition::Applied(Some(passed)) =
        transition(Some(&complete), GoalAction::EvaluationPassed)
    else {
        panic!("a passed evaluation applies to a complete goal");
    };
    assert_eq!(passed.status, GoalStatus::Complete);
    assert_eq!(passed.consecutive_completion_rejections, Some(0));
}

#[test]
fn a_rejected_evaluation_clears_the_pause_reason() {
    let mut complete = sample_goal_with_status(GoalStatus::Complete);
    complete.pause_reason = Some("旧理由".into());
    let GoalTransition::Applied(Some(back)) =
        transition(Some(&complete), GoalAction::EvaluationFailed)
    else {
        panic!("a rejected evaluation applies to a complete goal");
    };
    assert_eq!(back.pause_reason, None);
}

#[test]
fn a_blocked_evaluation_applies_to_an_active_or_complete_goal() {
    for status in [GoalStatus::Active, GoalStatus::Complete] {
        let goal = sample_goal_with_status(status);
        let GoalTransition::Applied(Some(paused)) =
            transition(Some(&goal), GoalAction::EvaluationBlocked)
        else {
            panic!("a blocked evaluation pauses a {status:?} goal");
        };
        assert_eq!(paused.status, GoalStatus::Paused);
    }
    let paused = sample_goal_with_status(GoalStatus::Paused);
    assert_eq!(
        transition(Some(&paused), GoalAction::EvaluationBlocked),
        GoalTransition::Rejected(Rejection::NotActive)
    );
}

#[test]
fn pause_validation_keeps_or_lifts_the_pause() {
    let paused = sample_goal_with_status(GoalStatus::Paused);
    let GoalTransition::Applied(Some(kept)) = transition(Some(&paused), GoalAction::PauseAccepted)
    else {
        panic!("an accepted pause applies to a paused goal");
    };
    assert_eq!(kept.status, GoalStatus::Paused);
    assert_eq!(kept.revision, paused.revision + 1);

    let GoalTransition::Applied(Some(lifted)) =
        transition(Some(&paused), GoalAction::PauseRejected)
    else {
        panic!("a rejected pause applies to a paused goal");
    };
    assert_eq!(lifted.status, GoalStatus::Active);

    let active = sample_goal();
    for action in [GoalAction::PauseAccepted, GoalAction::PauseRejected] {
        assert_eq!(
            transition(Some(&active), action.clone()),
            GoalTransition::Rejected(Rejection::NotPaused),
            "{action:?} needs a paused goal"
        );
    }
}

#[test]
fn the_budget_limit_applies_only_to_an_active_goal_with_a_budget() {
    let goal = sample_goal();
    let GoalTransition::Applied(Some(limited)) = transition(Some(&goal), GoalAction::BudgetReached)
    else {
        panic!("an active goal with a budget can hit the budget limit");
    };
    assert_eq!(limited.status, GoalStatus::BudgetLimited);
    assert_eq!(
        limited.token_budget, goal.token_budget,
        "the budget itself is unchanged"
    );

    let mut unbudgeted = sample_goal();
    unbudgeted.token_budget = None;
    assert_eq!(
        transition(Some(&unbudgeted), GoalAction::BudgetReached),
        GoalTransition::Rejected(Rejection::NoBudget)
    );
    for status in [
        GoalStatus::Paused,
        GoalStatus::BudgetLimited,
        GoalStatus::Complete,
    ] {
        let goal = sample_goal_with_status(status);
        assert_eq!(
            transition(Some(&goal), GoalAction::BudgetReached),
            GoalTransition::Rejected(Rejection::NotActive),
            "a {status:?} goal does not hit the budget limit"
        );
    }
}

#[test]
fn the_budget_limit_is_rejected_for_a_goal_without_a_budget() {
    // 没有预算的目标不因用量停下，用量再大也一样。
    let mut unbudgeted = sample_goal();
    unbudgeted.token_budget = None;
    unbudgeted.tokens_used = 1_000_000;
    assert_eq!(
        transition(Some(&unbudgeted), GoalAction::BudgetReached),
        GoalTransition::Rejected(Rejection::NoBudget)
    );
}

#[test]
fn a_circuit_break_pauses_an_active_or_complete_goal() {
    for status in [GoalStatus::Active, GoalStatus::Complete] {
        let goal = sample_goal_with_status(status);
        let GoalTransition::Applied(Some(paused)) =
            transition(Some(&goal), GoalAction::CircuitBroken)
        else {
            panic!("a circuit break pauses a {status:?} goal");
        };
        assert_eq!(paused.status, GoalStatus::Paused);
        assert_eq!(
            paused.consecutive_completion_rejections, goal.consecutive_completion_rejections,
            "the breaker records the pause and leaves the counters as they are"
        );
    }
    let paused = sample_goal_with_status(GoalStatus::Paused);
    assert_eq!(
        transition(Some(&paused), GoalAction::CircuitBroken),
        GoalTransition::Rejected(Rejection::NotActive)
    );
}

#[test]
fn an_interrupt_or_a_failed_run_pauses_an_active_or_complete_goal() {
    // 等待评估的目标（`complete`）被用户中断，或这次 Run 没有正常结束：它没有经过评估，不能
    // 留在 `complete`，转为暂停（设计 4.4.1 节：两种时机的中断结果相同）。
    for action in [GoalAction::Interrupted, GoalAction::RunFailedOrStopped] {
        for status in [GoalStatus::Active, GoalStatus::Complete] {
            let goal = sample_goal_with_status(status);
            let GoalTransition::Applied(Some(paused)) = transition(Some(&goal), action.clone())
            else {
                panic!("{action:?} pauses a {status:?} goal");
            };
            assert_eq!(paused.status, GoalStatus::Paused);
            assert_eq!(
                paused.consecutive_completion_rejections, goal.consecutive_completion_rejections,
                "{action:?} leaves the counters as they are"
            );
        }
        // 已经停下（暂停或预算用完）的目标不再改动。
        for status in [GoalStatus::Paused, GoalStatus::BudgetLimited] {
            let goal = sample_goal_with_status(status);
            assert_eq!(
                transition(Some(&goal), action.clone()),
                GoalTransition::Rejected(Rejection::NotActive),
                "{action:?} does not touch a {status:?} goal"
            );
        }
    }
}

#[test]
fn clearing_works_for_every_status_and_fails_without_a_goal() {
    for status in [
        GoalStatus::Active,
        GoalStatus::Paused,
        GoalStatus::BudgetLimited,
        GoalStatus::Complete,
    ] {
        let goal = sample_goal_with_status(status);
        assert_eq!(
            transition(Some(&goal), GoalAction::Clear),
            GoalTransition::Applied(None),
            "a {status:?} goal can be cleared"
        );
    }
    assert_eq!(
        transition(None, GoalAction::Clear),
        GoalTransition::Rejected(Rejection::NoGoal)
    );
}

#[test]
fn a_pause_reason_is_stored_trimmed() {
    let goal = sample_goal();
    let GoalTransition::Applied(Some(paused)) = transition(
        Some(&goal),
        GoalAction::RequestPause {
            reason: "  需要凭据 ".into(),
        },
    ) else {
        panic!("a pause request with a reason pauses the goal");
    };
    assert_eq!(paused.pause_reason.as_deref(), Some("需要凭据"));
}

#[test]
fn an_objective_at_the_length_limit_is_accepted_and_counted_by_characters() {
    let at_limit = "a".repeat(4_000);
    assert!(matches!(
        transition(
            None,
            GoalAction::Create {
                objective: at_limit,
                token_budget: None,
                checkpoint_policy: None
            }
        ),
        GoalTransition::Applied(Some(_))
    ));
    // 长度按字符计，不按字节计：4000 个汉字也在上限之内。
    let wide = "目".repeat(4_000);
    assert!(matches!(
        transition(
            None,
            GoalAction::Create {
                objective: wide,
                token_budget: None,
                checkpoint_policy: None
            }
        ),
        GoalTransition::Applied(Some(_))
    ));
}

#[test]
fn a_rejected_action_leaves_the_goal_untouched() {
    let mut goal = sample_goal_with_status(GoalStatus::Paused);
    goal.revision = 5;
    let before = goal.clone();
    assert_eq!(
        transition(Some(&goal), GoalAction::Pause),
        GoalTransition::Rejected(Rejection::NotActive)
    );
    assert_eq!(goal, before);
}

#[test]
fn a_status_change_keeps_every_other_field() {
    let mut goal = sample_goal();
    goal.objective = "迁移到 Y".into();
    goal.tokens_used = 123;
    goal.time_used_seconds = 45;
    goal.turns_evaluated = 3;
    goal.created_at = 10;
    goal.updated_at = 20;
    goal.idle_rounds = 1;
    let GoalTransition::Applied(Some(paused)) = transition(Some(&goal), GoalAction::Pause) else {
        panic!("pausing an active goal succeeds");
    };
    let mut expected = goal.clone();
    expected.status = GoalStatus::Paused;
    expected.revision = goal.revision + 1;
    assert_eq!(paused, expected);
}

#[test]
fn a_goal_survives_a_json_round_trip_and_drops_the_in_memory_fields() {
    use context_management_contracts::transcript::transcript::GoalCheckpointPolicy;
    let mut goal = sample_goal();
    goal.revision = 4;
    goal.pause_reason = Some("需要凭据".into());
    goal.idle_rounds = 2;
    goal.checkpoint_policy = Some(GoalCheckpointPolicy {
        stage_boundary_pause: true,
        source: "objective".into(),
    });
    let text = serde_json::to_string(&goal).expect("a goal serializes");
    let stored: serde_json::Value = serde_json::from_str(&text).expect("the text is JSON");
    assert_eq!(stored["revision"], 4);
    assert_eq!(stored["status"], "active");
    assert_eq!(stored["tokensUsed"], 0);
    assert_eq!(stored["checkpointPolicy"]["stageBoundaryPause"], true);
    assert!(
        stored.get("pauseReason").is_none() && stored.get("idleRounds").is_none(),
        "the two in-memory fields are not persisted: {stored}"
    );

    let loaded: Goal = serde_json::from_str(&text).expect("a goal deserializes");
    // 读回的目标带默认的两个进程内字段，所以它与写入前的目标只差这两项。
    goal.pause_reason = None;
    goal.idle_rounds = 0;
    assert_eq!(loaded, goal);
    // 两个进程内字段读回后是默认值，后续的计数从 0 开始。
    assert_eq!(loaded.idle_rounds, 0);
}

#[test]
fn a_goal_without_a_revision_loads_as_revision_zero() {
    // 旧数据没有 `revision` 字段，按 0 读取（设计 5.2.1 节）。
    let json = serde_json::json!({
        "threadId": "s", "goalId": "g1", "objective": "迁移到 Y", "status": "paused",
        "tokenBudget": null, "tokensUsed": 0, "timeUsedSeconds": 0, "turnsEvaluated": 0,
        "consecutiveCompletionRejections": null, "consecutiveEvaluationFailures": 0,
        "createdAt": 1, "updatedAt": 1
    });
    let goal: Goal = serde_json::from_value(json).expect("a stored goal without a revision loads");
    assert_eq!(goal.revision, 0);
    assert_eq!(goal.status, GoalStatus::Paused);
    assert!(goal.latest_evaluation.is_none());
}
