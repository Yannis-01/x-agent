//! goal 业务接口的集成测试入口：`GoalService` 的校验、状态迁移与写入。

#[path = "support/mod.rs"]
mod support;

use std::sync::Arc;

use codeagent_plugin_execution_plans::goal::clock::Clock;
use codeagent_plugin_execution_plans::goal::service::{
    GoalError, GoalService, SetOutcome, StatusAction,
};
use codeagent_plugin_execution_plans::goal::state::{Goal, GoalStatus, Rejection};
use codeagent_plugin_execution_plans::goal::store::StoreError;
use support::{FakeSessionMeta, meta_service, sample_goal, sample_goal_with_status};

/// 写入方插件名与两个字段名（设计 5.5 节）。
const PLUGIN: &str = "goal";
const GOAL_KEY: &str = "thread_goal";
const PENDING_KEY: &str = "pending_goal_replacement";

/// 一个固定的时钟：`now_ms` 恒为构造时给定的值。
struct FixedClock(u64);

impl Clock for FixedClock {
    fn now_ms(&self) -> u64 {
        self.0
    }
}

fn service_with(meta: FakeSessionMeta) -> GoalService {
    GoalService::new(meta_service(meta))
}

fn json_of(goal: &Goal) -> serde_json::Value {
    serde_json::to_value(goal).expect("a goal serializes")
}

/// 一个带着指定目标的假元数据。
fn service_holding(goal: Goal) -> GoalService {
    service_with(FakeSessionMeta::new().with_goal(&json_of(&goal)))
}

/// 一个带着进行中目标的假元数据。
fn service_with_goal(objective: &str) -> GoalService {
    let mut goal = sample_goal_with_status(GoalStatus::Active);
    goal.objective = objective.to_owned();
    service_holding(goal)
}

fn service_with_goal_of_status(status: GoalStatus) -> GoalService {
    service_holding(sample_goal_with_status(status))
}

/// 一个真正触顶的目标：已用 token 不少于预算。
fn budget_limited_goal() -> Goal {
    let mut goal = sample_goal_with_status(GoalStatus::BudgetLimited);
    goal.tokens_used = 1_000;
    goal
}

/// 当前时间（毫秒），用来核对默认时钟。
fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("the system clock is after the unix epoch")
        .as_millis() as u64
}

// ---------------------------------------------------------------------------
// 简报里的六个测试
// ---------------------------------------------------------------------------

#[tokio::test]
async fn setting_a_goal_when_none_exists_creates_it() {
    let service = service_with(FakeSessionMeta::new());
    let outcome = service
        .set(&"s".into(), "迁移到 Y", Some(100_000), false)
        .await
        .unwrap();
    assert!(matches!(outcome, SetOutcome::Created(_)));
    let goal = service.get(&"s".into()).await.unwrap().unwrap();
    assert_eq!(goal.objective, "迁移到 Y");
    assert_eq!(goal.token_budget, Some(100_000));
    assert_eq!(goal.status, GoalStatus::Active);
}

#[tokio::test]
async fn setting_a_different_objective_on_an_unfinished_goal_asks_for_confirmation() {
    let service = service_with_goal("旧目标");
    let outcome = service
        .set(&"s".into(), "新目标", None, false)
        .await
        .unwrap();
    let SetOutcome::NeedsConfirmation { current, pending } = outcome else {
        panic!("a different objective on an unfinished goal needs confirmation");
    };
    assert_eq!(current.objective, "旧目标");
    assert_eq!(pending.objective, "新目标");
    assert_eq!(
        service.get(&"s".into()).await.unwrap().unwrap().objective,
        "旧目标"
    );
}

#[tokio::test]
async fn a_confirmed_request_with_a_matching_pending_replacement_replaces_the_goal() {
    let service = service_with_goal("旧目标");
    service
        .set(&"s".into(), "新目标", None, false)
        .await
        .unwrap();
    let outcome = service
        .set(&"s".into(), "新目标", None, true)
        .await
        .unwrap();
    assert!(matches!(outcome, SetOutcome::Replaced(_)));
    let goal = service.get(&"s".into()).await.unwrap().unwrap();
    assert_eq!(goal.objective, "新目标");
    assert_ne!(goal.goal_id, "g1");
}

#[tokio::test]
async fn confirming_without_a_pending_replacement_is_an_error() {
    let service = service_with_goal("旧目标");
    let error = service
        .set(&"s".into(), "新目标", None, true)
        .await
        .unwrap_err();
    assert!(matches!(error, GoalError::NoPendingReplacement));
}

#[tokio::test]
async fn setting_the_same_objective_updates_the_existing_goal() {
    let service = service_with_goal("目标");
    let outcome = service
        .set(&"s".into(), "目标", Some(500), false)
        .await
        .unwrap();
    assert!(matches!(outcome, SetOutcome::Updated(_)));
    let goal = service.get(&"s".into()).await.unwrap().unwrap();
    assert_eq!(goal.goal_id, "g1");
    assert_eq!(goal.token_budget, Some(500));
}

#[tokio::test]
async fn raising_the_budget_reactivates_a_budget_limited_goal() {
    let service = service_with_goal_of_status(GoalStatus::BudgetLimited);
    let goal = service
        .set_budget(&"s".into(), Some(5_000))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(goal.status, GoalStatus::Active);
}

// ---------------------------------------------------------------------------
// 创建
// ---------------------------------------------------------------------------

#[tokio::test]
async fn a_created_goal_belongs_to_the_session_and_carries_the_current_time() {
    let service =
        service_with(FakeSessionMeta::new()).with_clock(Arc::new(FixedClock(1_700_000_000_000)));
    let SetOutcome::Created(goal) = service
        .set(&"s".into(), "迁移到 Y", None, false)
        .await
        .unwrap()
    else {
        panic!("setting a goal when none exists creates it");
    };
    assert_eq!(goal.thread_id, "s");
    assert!(!goal.goal_id.is_empty());
    assert_eq!(goal.revision, 1);
    assert_eq!(goal.created_at, 1_700_000_000_000);
    assert_eq!(goal.updated_at, 1_700_000_000_000);
    assert_eq!(goal.tokens_used, 0);
    assert_eq!(goal.turns_evaluated, 0);
    assert!(goal.latest_evaluation.is_none());
    assert_eq!(goal.consecutive_completion_rejections, Some(0));
    assert_eq!(goal.consecutive_evaluation_failures, Some(0));
}

#[tokio::test]
async fn the_default_clock_stamps_the_system_time() {
    let service = service_with(FakeSessionMeta::new());
    let before = now_ms();
    let SetOutcome::Created(goal) = service
        .set(&"s".into(), "迁移到 Y", None, false)
        .await
        .unwrap()
    else {
        panic!("setting a goal when none exists creates it");
    };
    let after = now_ms();
    assert!(
        goal.created_at >= before && goal.created_at <= after,
        "the default clock is the system clock"
    );
    assert_eq!(goal.updated_at, goal.created_at);
}

#[tokio::test]
async fn creating_a_goal_clears_a_pending_replacement_left_by_an_earlier_goal() {
    let meta = FakeSessionMeta::new();
    meta.insert(
        PLUGIN,
        PENDING_KEY,
        serde_json::json!({
            "existingGoalId": "g0",
            "objective": "更早的新目标",
            "tokenBudget": null,
            "checkpointPolicy": null
        }),
    );
    let service = service_with(meta.clone());
    let outcome = service
        .set(&"s".into(), "迁移到 Y", None, false)
        .await
        .unwrap();
    assert!(matches!(outcome, SetOutcome::Created(_)));
    assert!(
        meta.value(PLUGIN, PENDING_KEY).is_none(),
        "a new goal leaves no stale confirmation behind"
    );
}

#[tokio::test]
async fn a_created_goal_gets_the_checkpoint_policy_inferred_from_its_objective() {
    let service = service_with(FakeSessionMeta::new());
    let SetOutcome::Created(goal) = service
        .set(
            &"s".into(),
            "分三个阶段完成迁移，每个阶段结束后暂停等我确认",
            None,
            false,
        )
        .await
        .unwrap()
    else {
        panic!("setting a goal when none exists creates it");
    };
    let policy = goal.checkpoint_policy.expect("the policy is inferred");
    assert!(policy.stage_boundary_pause);
    assert_eq!(policy.source, "objective");
}

#[tokio::test]
async fn a_created_goal_without_the_policy_words_has_no_policy() {
    let service = service_with(FakeSessionMeta::new());
    let SetOutcome::Created(goal) = service
        .set(&"s".into(), "迁移到 Y", None, false)
        .await
        .unwrap()
    else {
        panic!("setting a goal when none exists creates it");
    };
    assert!(goal.checkpoint_policy.is_none());
}

#[tokio::test]
async fn an_empty_or_overlong_objective_is_rejected_and_nothing_is_written() {
    let meta = FakeSessionMeta::new();
    let service = service_with(meta.clone());
    assert!(matches!(
        service
            .set(&"s".into(), "  ", None, false)
            .await
            .unwrap_err(),
        GoalError::Rejected(Rejection::EmptyObjective)
    ));
    let long = "a".repeat(4_001);
    assert!(matches!(
        service
            .set(&"s".into(), &long, None, false)
            .await
            .unwrap_err(),
        GoalError::Rejected(Rejection::ObjectiveTooLong)
    ));
    assert!(meta.value(PLUGIN, GOAL_KEY).is_none());
}

#[tokio::test]
async fn setting_a_goal_after_a_completed_one_creates_a_new_one() {
    let service = service_with_goal_of_status(GoalStatus::Complete);
    let outcome = service
        .set(&"s".into(), "下一个目标", None, false)
        .await
        .unwrap();
    assert!(matches!(outcome, SetOutcome::Created(_)));
    let goal = service.get(&"s".into()).await.unwrap().unwrap();
    assert_eq!(goal.objective, "下一个目标");
    assert_eq!(goal.status, GoalStatus::Active);
    assert_ne!(goal.goal_id, "g1");
    assert_eq!(goal.tokens_used, 0, "a new goal starts with fresh usage");
}

// ---------------------------------------------------------------------------
// 替换与待替换记录
// ---------------------------------------------------------------------------

#[tokio::test]
async fn creating_a_goal_leaves_the_pending_key_untouched_when_no_record_exists() {
    // 没有待替换记录时不做删除：删除会在转录里追加一条墓碑事件，这里没有必要。
    let meta = FakeSessionMeta::new();
    let service = service_with(meta.clone());
    service
        .set(&"s".into(), "迁移到 Y", None, false)
        .await
        .unwrap();
    assert!(meta.value(PLUGIN, PENDING_KEY).is_none());
    assert!(!meta.was_deleted(PLUGIN, PENDING_KEY));
}

#[tokio::test]
async fn creating_a_goal_removes_a_stale_pending_record() {
    let meta = FakeSessionMeta::new();
    let mut complete = sample_goal_with_status(GoalStatus::Complete);
    complete.objective = "旧目标".into();
    meta.insert(PLUGIN, GOAL_KEY, json_of(&complete));
    meta.insert(
        PLUGIN,
        PENDING_KEY,
        serde_json::json!({
            "existingGoalId": "g1",
            "objective": "新目标",
            "tokenBudget": null,
            "checkpointPolicy": null
        }),
    );
    let service = service_with(meta.clone());
    service
        .set(&"s".into(), "再下一个目标", None, false)
        .await
        .unwrap();
    assert!(meta.was_deleted(PLUGIN, PENDING_KEY));
    assert!(meta.value(PLUGIN, PENDING_KEY).is_none());
}

#[tokio::test]
async fn a_replacement_request_stores_the_record_with_its_budget_and_policy() {
    let mut goal = sample_goal();
    goal.objective = "旧目标".into();
    let meta = FakeSessionMeta::new().with_goal(&json_of(&goal));
    let service = service_with(meta.clone());
    service
        .set(
            &"s".into(),
            "分三个阶段完成迁移，每个阶段结束后暂停等我确认",
            Some(300),
            false,
        )
        .await
        .unwrap();
    let stored = meta
        .value(PLUGIN, PENDING_KEY)
        .expect("the pending replacement is stored");
    assert_eq!(stored["existingGoalId"], serde_json::json!("g1"));
    assert_eq!(
        stored["objective"],
        serde_json::json!("分三个阶段完成迁移，每个阶段结束后暂停等我确认")
    );
    assert_eq!(stored["tokenBudget"], serde_json::json!(300));
    assert_eq!(
        stored["checkpointPolicy"],
        serde_json::json!({ "stageBoundaryPause": true, "source": "objective" })
    );
}

#[tokio::test]
async fn a_second_replacement_request_replaces_the_stored_record() {
    let meta = FakeSessionMeta::new();
    let service = service_with(meta.clone());
    service
        .set(&"s".into(), "第一个新目标", None, false)
        .await
        .unwrap();
    let outcome = service
        .set(&"s".into(), "第二个新目标", None, false)
        .await
        .unwrap();
    let SetOutcome::NeedsConfirmation { pending, .. } = outcome else {
        panic!("a different objective on an unfinished goal needs confirmation");
    };
    assert_eq!(pending.objective, "第二个新目标");
    assert_eq!(
        meta.value(PLUGIN, PENDING_KEY).unwrap()["objective"],
        serde_json::json!("第二个新目标")
    );
}

#[tokio::test]
async fn a_replaced_goal_is_a_fresh_record_in_active_state() {
    let mut goal = sample_goal();
    goal.tokens_used = 800;
    goal.turns_evaluated = 4;
    goal.time_used_seconds = 90;
    goal.revision = 6;
    let service = service_holding(goal);
    service
        .set(&"s".into(), "新目标", Some(50), false)
        .await
        .unwrap();
    let SetOutcome::Replaced(replaced) = service
        .set(&"s".into(), "新目标", Some(50), true)
        .await
        .unwrap()
    else {
        panic!("a confirmed request replaces the goal");
    };
    assert_eq!(replaced.objective, "新目标");
    assert_eq!(replaced.token_budget, Some(50));
    assert_eq!(replaced.status, GoalStatus::Active);
    assert_ne!(replaced.goal_id, "g1");
    assert_eq!(replaced.tokens_used, 0);
    assert_eq!(replaced.turns_evaluated, 0);
    assert_eq!(replaced.time_used_seconds, 0);
    assert_eq!(replaced.revision, 1);
}

#[tokio::test]
async fn a_replacement_can_be_confirmed_for_a_goal_in_any_unfinished_status() {
    for status in [
        GoalStatus::Active,
        GoalStatus::Paused,
        GoalStatus::BudgetLimited,
    ] {
        let service = service_with_goal_of_status(status);
        service
            .set(&"s".into(), "新目标", None, false)
            .await
            .unwrap();
        let outcome = service
            .set(&"s".into(), "新目标", None, true)
            .await
            .unwrap();
        assert!(
            matches!(outcome, SetOutcome::Replaced(_)),
            "a {status:?} goal can be replaced"
        );
    }
}

#[tokio::test]
async fn a_replacement_clears_the_stored_record() {
    let meta = FakeSessionMeta::new();
    let service = service_with(meta.clone());
    service
        .set(&"s".into(), "迁移到 Y", None, false)
        .await
        .unwrap();
    service
        .set(&"s".into(), "新目标", None, false)
        .await
        .unwrap();
    assert!(meta.value(PLUGIN, PENDING_KEY).is_some());
    service
        .set(&"s".into(), "新目标", None, true)
        .await
        .unwrap();
    assert!(meta.value(PLUGIN, PENDING_KEY).is_none());
}

#[tokio::test]
async fn confirming_with_a_different_objective_is_a_mismatch() {
    let service = service_with_goal("旧目标");
    service
        .set(&"s".into(), "新目标", None, false)
        .await
        .unwrap();
    let error = service
        .set(&"s".into(), "另一个新目标", None, true)
        .await
        .unwrap_err();
    assert!(matches!(error, GoalError::PendingMismatch));
    // 目标没有被替换。
    assert_eq!(
        service.get(&"s".into()).await.unwrap().unwrap().objective,
        "旧目标"
    );
}

#[tokio::test]
async fn confirming_with_a_different_budget_is_a_mismatch() {
    for (requested, stored) in [(Some(200), Some(100)), (None, Some(100)), (Some(100), None)] {
        let service = service_with_goal("旧目标");
        service
            .set(&"s".into(), "新目标", stored, false)
            .await
            .unwrap();
        let error = service
            .set(&"s".into(), "新目标", requested, true)
            .await
            .unwrap_err();
        assert!(
            matches!(error, GoalError::PendingMismatch),
            "confirming with {requested:?} against a record of {stored:?} is a mismatch"
        );
    }
}

#[tokio::test]
async fn a_confirmed_request_without_any_goal_is_an_error_and_writes_nothing() {
    let meta = FakeSessionMeta::new();
    let service = service_with(meta.clone());
    let error = service
        .set(&"s".into(), "新目标", None, true)
        .await
        .unwrap_err();
    assert!(matches!(error, GoalError::NoPendingReplacement));
    assert!(meta.value(PLUGIN, GOAL_KEY).is_none());
    assert!(meta.value(PLUGIN, PENDING_KEY).is_none());
}

#[tokio::test]
async fn a_replacement_whose_write_fails_leaves_the_old_goal_and_no_record() {
    // 待替换记录只用于一次确认。写入新目标失败时，旧目标保持不变，记录已经用掉：
    // 用户重新提交替换请求即可，不会留下一条指向旧目标的记录。
    let meta = FakeSessionMeta::new();
    let service = service_with(meta.clone());
    service
        .set(&"s".into(), "旧目标", None, false)
        .await
        .unwrap();
    service
        .set(&"s".into(), "新目标", None, false)
        .await
        .unwrap();
    // 让写入新目标失败：写入之后被别人覆盖，业务接口按“被覆盖”报告。
    meta.overwrite_on_next_write(serde_json::json!({"revision": 99}));
    let error = service
        .set(&"s".into(), "新目标", None, true)
        .await
        .unwrap_err();
    assert!(matches!(error, GoalError::Store(StoreError::Overwritten)));
    assert!(meta.value(PLUGIN, PENDING_KEY).is_none());
    assert!(meta.was_deleted(PLUGIN, PENDING_KEY));
}

#[tokio::test]
async fn a_record_that_no_longer_points_at_the_current_goal_is_a_mismatch() {
    // 待替换记录指向的是更早的那个目标：现在的目标不是它要替换的对象。
    let meta = FakeSessionMeta::new();
    let mut current = sample_goal();
    current.goal_id = "g2".into();
    current.objective = "用户另建的目标".into();
    meta.insert(PLUGIN, GOAL_KEY, json_of(&current));
    meta.insert(
        PLUGIN,
        PENDING_KEY,
        serde_json::json!({
            "existingGoalId": "g1",
            "objective": "新目标",
            "tokenBudget": null,
            "checkpointPolicy": null
        }),
    );
    let service = service_with(meta);
    let error = service
        .set(&"s".into(), "新目标", None, true)
        .await
        .unwrap_err();
    assert!(matches!(error, GoalError::PendingMismatch));
    assert_eq!(
        service.get(&"s".into()).await.unwrap().unwrap().objective,
        "用户另建的目标"
    );
}

#[tokio::test]
async fn a_stale_record_cannot_replace_a_completed_goal() {
    // 待替换记录是目标完成之前留下的。已完成的目标没有可替换的内容，不能被它替换掉。
    let meta = FakeSessionMeta::new();
    let mut complete = sample_goal_with_status(GoalStatus::Complete);
    complete.objective = "旧目标".into();
    meta.insert(PLUGIN, GOAL_KEY, json_of(&complete));
    meta.insert(
        PLUGIN,
        PENDING_KEY,
        serde_json::json!({
            "existingGoalId": "g1",
            "objective": "新目标",
            "tokenBudget": null,
            "checkpointPolicy": null
        }),
    );
    let service = service_with(meta);
    let error = service
        .set(&"s".into(), "新目标", None, true)
        .await
        .unwrap_err();
    assert!(matches!(
        error,
        GoalError::Rejected(Rejection::AlreadyComplete)
    ));
    assert_eq!(
        service.get(&"s".into()).await.unwrap().unwrap().objective,
        "旧目标"
    );
}

// ---------------------------------------------------------------------------
// 文本相同：更新现有目标
// ---------------------------------------------------------------------------

#[tokio::test]
async fn setting_the_same_objective_resets_the_counters_and_lifts_a_model_pause() {
    let mut goal = sample_goal_with_status(GoalStatus::Paused);
    goal.consecutive_completion_rejections = Some(2);
    goal.consecutive_evaluation_failures = Some(1);
    let service = service_holding(goal);
    let SetOutcome::Updated(updated) = service
        .set(&"s".into(), "迁移到 Y", None, false)
        .await
        .unwrap()
    else {
        panic!("setting the same objective updates the goal");
    };
    assert_eq!(updated.goal_id, "g1", "the same objective keeps the goal");
    assert_eq!(updated.consecutive_completion_rejections, Some(0));
    assert_eq!(updated.consecutive_evaluation_failures, Some(0));
    assert_eq!(updated.revision, 2, "updating is one write");
}

#[tokio::test]
async fn setting_the_same_objective_reactivates_a_budget_limited_goal_only_if_the_budget_allows_it()
{
    let service = service_holding(budget_limited_goal());
    let SetOutcome::Updated(updated) = service
        .set(&"s".into(), "迁移到 Y", Some(5_000), false)
        .await
        .unwrap()
    else {
        panic!("setting the same objective updates the goal");
    };
    assert_eq!(updated.status, GoalStatus::Active);
    assert_eq!(updated.token_budget, Some(5_000));

    let service = service_holding(budget_limited_goal());
    let SetOutcome::Updated(updated) = service
        .set(&"s".into(), "迁移到 Y", Some(500), false)
        .await
        .unwrap()
    else {
        panic!("setting the same objective updates the goal");
    };
    assert_eq!(
        updated.status,
        GoalStatus::BudgetLimited,
        "a goal that is still over its budget stays budget_limited"
    );
    assert_eq!(updated.token_budget, Some(500));
}

#[tokio::test]
async fn setting_the_same_objective_resets_the_counters_on_an_active_goal() {
    let mut goal = sample_goal();
    goal.consecutive_completion_rejections = Some(2);
    goal.consecutive_evaluation_failures = Some(3);
    let service = service_holding(goal);
    let SetOutcome::Updated(updated) = service
        .set(&"s".into(), "迁移到 Y", None, false)
        .await
        .unwrap()
    else {
        panic!("setting the same objective updates the goal");
    };
    assert_eq!(updated.status, GoalStatus::Active);
    assert_eq!(updated.consecutive_completion_rejections, Some(0));
    assert_eq!(updated.consecutive_evaluation_failures, Some(0));
}

#[tokio::test]
async fn setting_the_same_objective_on_a_paused_goal_makes_it_active() {
    let service = service_with_goal_of_status(GoalStatus::Paused);
    let SetOutcome::Updated(updated) = service
        .set(&"s".into(), "迁移到 Y", None, false)
        .await
        .unwrap()
    else {
        panic!("setting the same objective updates the goal");
    };
    assert_eq!(updated.status, GoalStatus::Active);
    assert_eq!(updated.revision, 2, "re-submitting the goal is one write");
}

#[tokio::test]
async fn setting_the_same_objective_resets_the_counters_even_when_the_goal_stays_budget_limited() {
    let mut goal = budget_limited_goal();
    goal.consecutive_completion_rejections = Some(2);
    goal.consecutive_evaluation_failures = Some(1);
    let service = service_holding(goal);
    let SetOutcome::Updated(updated) = service
        .set(&"s".into(), "迁移到 Y", Some(500), false)
        .await
        .unwrap()
    else {
        panic!("setting the same objective updates the goal");
    };
    assert_eq!(updated.status, GoalStatus::BudgetLimited);
    assert_eq!(updated.consecutive_completion_rejections, Some(0));
    assert_eq!(updated.consecutive_evaluation_failures, Some(0));
    assert_eq!(updated.revision, 2);
}

#[tokio::test]
async fn changing_the_budget_does_not_reset_the_counters() {
    // 修改预算不是重新提交目标：两个连续计数保持不变。
    let mut goal = sample_goal();
    goal.consecutive_completion_rejections = Some(2);
    goal.consecutive_evaluation_failures = Some(1);
    let service = service_holding(goal);
    let updated = service
        .set_budget(&"s".into(), Some(9_000))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(updated.consecutive_completion_rejections, Some(2));
    assert_eq!(updated.consecutive_evaluation_failures, Some(1));
}

#[tokio::test]
async fn updating_a_goal_keeps_its_usage() {
    let mut goal = sample_goal();
    goal.tokens_used = 420;
    goal.turns_evaluated = 3;
    let service = service_holding(goal);
    let SetOutcome::Updated(updated) = service
        .set(&"s".into(), "迁移到 Y", None, false)
        .await
        .unwrap()
    else {
        panic!("setting the same objective updates the goal");
    };
    assert_eq!(updated.tokens_used, 420);
    assert_eq!(updated.turns_evaluated, 3);
}

#[tokio::test]
async fn setting_the_same_objective_on_a_complete_goal_creates_a_new_goal() {
    let service = service_with_goal_of_status(GoalStatus::Complete);
    let outcome = service
        .set(&"s".into(), "迁移到 Y", None, false)
        .await
        .unwrap();
    assert!(matches!(outcome, SetOutcome::Created(_)));
}

// ---------------------------------------------------------------------------
// 预算
// ---------------------------------------------------------------------------

#[tokio::test]
async fn a_budget_limited_goal_that_is_still_over_budget_is_not_resumed_by_a_lower_budget() {
    let service = service_holding(budget_limited_goal());
    let error = service
        .set_budget(&"s".into(), Some(900))
        .await
        .unwrap_err();
    assert!(matches!(
        error,
        GoalError::Rejected(Rejection::BudgetNotRaised)
    ));
    // 目标没有被改动。
    let goal = service.get(&"s".into()).await.unwrap().unwrap();
    assert_eq!(goal.status, GoalStatus::BudgetLimited);
    assert_eq!(goal.token_budget, Some(1_000));
    assert_eq!(goal.revision, 1);
}

#[tokio::test]
async fn clearing_the_budget_reactivates_a_budget_limited_goal() {
    let service = service_holding(budget_limited_goal());
    let goal = service
        .set_budget(&"s".into(), None)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(goal.status, GoalStatus::Active);
    assert_eq!(goal.token_budget, None);
}

#[tokio::test]
async fn raising_the_budget_reactivates_a_goal_that_is_really_over_its_budget() {
    let service = service_holding(budget_limited_goal());
    let goal = service
        .set_budget(&"s".into(), Some(5_000))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(goal.status, GoalStatus::Active);
    assert_eq!(goal.token_budget, Some(5_000));
}

#[tokio::test]
async fn changing_the_budget_of_a_goal_that_is_not_budget_limited_keeps_its_status() {
    for status in [GoalStatus::Active, GoalStatus::Paused, GoalStatus::Complete] {
        let service = service_with_goal_of_status(status);
        let goal = service
            .set_budget(&"s".into(), Some(9_000))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(goal.token_budget, Some(9_000));
        assert_eq!(
            goal.status, status,
            "changing the budget keeps a {status:?} goal as it is"
        );
    }
}

#[tokio::test]
async fn setting_the_budget_without_a_goal_is_an_error() {
    let service = service_with(FakeSessionMeta::new());
    assert!(matches!(
        service.set_budget(&"s".into(), Some(5)).await.unwrap_err(),
        GoalError::Rejected(Rejection::NoGoal)
    ));
}

#[tokio::test]
async fn setting_the_budget_to_its_current_value_still_writes_and_bumps_the_revision() {
    let service = service_with_goal_of_status(GoalStatus::Active);
    let goal = service
        .set_budget(&"s".into(), Some(1_000))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(goal.revision, 2);
}

// ---------------------------------------------------------------------------
// 暂停、恢复、清除、读取
// ---------------------------------------------------------------------------

#[tokio::test]
async fn pausing_an_active_goal_pauses_it_and_persists_the_change() {
    let service = service_with_goal_of_status(GoalStatus::Active);
    let goal = service.pause(&"s".into()).await.unwrap();
    assert_eq!(goal.status, GoalStatus::Paused);
    assert_eq!(goal.revision, 2);
    assert_eq!(
        service.get(&"s".into()).await.unwrap().unwrap().status,
        GoalStatus::Paused
    );
}

#[tokio::test]
async fn pausing_a_goal_that_is_not_active_is_rejected_and_changes_nothing() {
    for status in [
        GoalStatus::Paused,
        GoalStatus::BudgetLimited,
        GoalStatus::Complete,
    ] {
        let service = service_with_goal_of_status(status);
        let error = service.pause(&"s".into()).await.unwrap_err();
        assert!(
            matches!(error, GoalError::Rejected(Rejection::NotActive)),
            "a {status:?} goal cannot be paused"
        );
        assert_eq!(
            service.get(&"s".into()).await.unwrap().unwrap().status,
            status
        );
    }
}

#[tokio::test]
async fn resuming_a_paused_goal_reactivates_it_and_clears_the_counters() {
    let mut paused = sample_goal_with_status(GoalStatus::Paused);
    paused.consecutive_completion_rejections = Some(3);
    let service = service_holding(paused);
    let goal = service.resume(&"s".into()).await.unwrap();
    assert_eq!(goal.status, GoalStatus::Active);
    assert_eq!(goal.consecutive_completion_rejections, Some(0));
    assert_eq!(goal.revision, 2);
}

#[tokio::test]
async fn resuming_a_goal_that_is_not_paused_is_rejected_and_changes_nothing() {
    for status in [GoalStatus::Active, GoalStatus::Complete] {
        let service = service_with_goal_of_status(status);
        let error = service.resume(&"s".into()).await.unwrap_err();
        assert!(
            matches!(error, GoalError::Rejected(Rejection::NotPaused)),
            "a {status:?} goal cannot be resumed"
        );
        assert_eq!(
            service.get(&"s".into()).await.unwrap().unwrap().status,
            status
        );
    }
}

#[tokio::test]
async fn resuming_a_budget_limited_goal_that_is_still_over_budget_is_rejected() {
    let service = service_holding(budget_limited_goal());
    assert!(matches!(
        service.resume(&"s".into()).await.unwrap_err(),
        GoalError::Rejected(Rejection::BudgetNotRaised)
    ));
}

#[tokio::test]
async fn resuming_a_budget_limited_goal_whose_budget_was_raised_elsewhere_reactivates_it() {
    let mut goal = budget_limited_goal();
    goal.token_budget = Some(5_000);
    let service = service_holding(goal);
    let goal = service.resume(&"s".into()).await.unwrap();
    assert_eq!(goal.status, GoalStatus::Active);
}

#[tokio::test]
async fn pause_resume_and_set_budget_are_rejected_when_there_is_no_goal() {
    let service = service_with(FakeSessionMeta::new());
    for error in [
        service.pause(&"s".into()).await.unwrap_err(),
        service.resume(&"s".into()).await.unwrap_err(),
        service.set_budget(&"s".into(), Some(5)).await.unwrap_err(),
    ] {
        assert!(matches!(error, GoalError::Rejected(Rejection::NoGoal)));
    }
    assert!(service.get(&"s".into()).await.unwrap().is_none());
}

#[tokio::test]
async fn clearing_a_session_without_a_goal_succeeds_and_writes_nothing() {
    // 清除是幂等的：没有目标时同样成功，不改动任何内容。
    let meta = FakeSessionMeta::new();
    let service = service_with(meta.clone());
    service.clear(&"s".into()).await.unwrap();
    assert!(service.get(&"s".into()).await.unwrap().is_none());
    assert!(!meta.was_deleted(PLUGIN, GOAL_KEY));
    assert!(!meta.was_deleted(PLUGIN, PENDING_KEY));
}

#[tokio::test]
async fn clearing_a_session_without_a_goal_leaves_a_lone_pending_replacement_alone() {
    // 没有目标时清除不写入也不删除，即使会话里还留着一条待替换记录。
    let meta = FakeSessionMeta::new();
    let pending = serde_json::json!({
        "existingGoalId": "g1",
        "objective": "新目标",
        "tokenBudget": null,
        "checkpointPolicy": null
    });
    meta.insert(PLUGIN, PENDING_KEY, pending.clone());
    let service = service_with(meta.clone());
    service.clear(&"s".into()).await.unwrap();
    assert_eq!(meta.value(PLUGIN, PENDING_KEY), Some(pending));
    assert!(!meta.was_deleted(PLUGIN, GOAL_KEY));
    assert!(!meta.was_deleted(PLUGIN, PENDING_KEY));
}

#[tokio::test]
async fn clearing_a_session_without_a_goal_succeeds_when_the_session_is_closed() {
    // 没有目标时清除不写入，所以会话已关闭也不影响它。
    let meta = FakeSessionMeta::new();
    let service = service_with(meta.clone());
    meta.close();
    service.clear(&"s".into()).await.unwrap();
}

#[tokio::test]
async fn clearing_removes_the_goal_and_the_pending_replacement() {
    let meta = FakeSessionMeta::new();
    let service = service_with(meta.clone());
    service
        .set(&"s".into(), "迁移到 Y", None, false)
        .await
        .unwrap();
    service
        .set(&"s".into(), "新目标", None, false)
        .await
        .unwrap();
    service.clear(&"s".into()).await.unwrap();
    assert!(service.get(&"s".into()).await.unwrap().is_none());
    assert!(meta.value(PLUGIN, GOAL_KEY).is_none());
    assert!(meta.value(PLUGIN, PENDING_KEY).is_none());
}

#[tokio::test]
async fn clearing_works_for_every_status() {
    for status in [
        GoalStatus::Active,
        GoalStatus::Paused,
        GoalStatus::BudgetLimited,
        GoalStatus::Complete,
    ] {
        let service = service_with_goal_of_status(status);
        service.clear(&"s".into()).await.unwrap();
        assert!(
            service.get(&"s".into()).await.unwrap().is_none(),
            "a {status:?} goal can be cleared"
        );
    }
}

#[tokio::test]
async fn getting_the_goal_of_another_session_returns_none() {
    let service = service_with_goal("目标");
    assert!(service.get(&"t".into()).await.unwrap().is_none());
}

// ---------------------------------------------------------------------------
// 写入失败
// ---------------------------------------------------------------------------

#[tokio::test]
async fn a_rejected_write_is_reported_as_a_store_error() {
    let meta = FakeSessionMeta::new();
    let service = service_with(meta.clone());
    meta.refuse_writes();
    let error = service
        .set(&"s".into(), "迁移到 Y", None, false)
        .await
        .unwrap_err();
    assert!(matches!(error, GoalError::Store(StoreError::Rejected)));
    assert!(meta.value(PLUGIN, GOAL_KEY).is_none());
}

#[tokio::test]
async fn a_write_to_a_closed_session_is_reported_as_not_active() {
    // 关闭的是业务接口实际使用的那一份假元数据。会话里有一个目标，所以清除需要真的删除。
    let meta = FakeSessionMeta::new().with_goal(&json_of(&sample_goal()));
    let service = service_with(meta.clone());
    meta.close();
    for error in [
        service.pause(&"s".into()).await.unwrap_err(),
        service.clear(&"s".into()).await.unwrap_err(),
    ] {
        assert!(matches!(error, GoalError::Store(StoreError::NotActive)));
    }
    // 删除没有被接受，目标还在。
    assert!(meta.value(PLUGIN, GOAL_KEY).is_some());
}

#[tokio::test]
async fn an_overwritten_write_is_reported_as_overwritten() {
    let meta = FakeSessionMeta::new();
    let service = service_with(meta.clone());
    service
        .set(&"s".into(), "迁移到 Y", None, false)
        .await
        .unwrap();
    meta.overwrite_on_next_write(serde_json::json!({"revision": 99}));
    let error = service.pause(&"s".into()).await.unwrap_err();
    assert!(matches!(error, GoalError::Store(StoreError::Overwritten)));
}

#[tokio::test]
async fn a_goal_that_does_not_parse_is_reported_as_unreadable() {
    let meta = FakeSessionMeta::new().with_goal(&serde_json::json!({"objective": "缺了其余字段"}));
    let service = service_with(meta);
    assert!(matches!(
        service.get(&"s".into()).await.unwrap_err(),
        GoalError::Store(StoreError::Unreadable)
    ));
    assert!(matches!(
        service.pause(&"s".into()).await.unwrap_err(),
        GoalError::Store(StoreError::Unreadable)
    ));
}

// ---------------------------------------------------------------------------
// 状态变化的统一入口 `apply`
// ---------------------------------------------------------------------------

#[tokio::test]
async fn apply_pauses_an_active_goal() {
    let service = service_with_goal_of_status(GoalStatus::Active);
    let goal = service
        .apply(&"s".into(), StatusAction::Pause)
        .await
        .unwrap()
        .expect("pausing keeps the goal");
    assert_eq!(goal.status, GoalStatus::Paused);
    assert_eq!(goal.revision, 2, "a status change is one write");
    assert_eq!(
        service.get(&"s".into()).await.unwrap().unwrap().status,
        GoalStatus::Paused,
        "the change is persisted at once"
    );
}

#[tokio::test]
async fn apply_resumes_a_paused_goal_and_clears_the_completion_rejections() {
    let mut paused = sample_goal_with_status(GoalStatus::Paused);
    paused.consecutive_completion_rejections = Some(2);
    let service = service_holding(paused);
    let goal = service
        .apply(&"s".into(), StatusAction::Resume)
        .await
        .unwrap()
        .expect("resuming keeps the goal");
    assert_eq!(goal.status, GoalStatus::Active);
    assert_eq!(goal.consecutive_completion_rejections, Some(0));
    assert_eq!(goal.revision, 2);
}

#[tokio::test]
async fn apply_marks_an_active_goal_with_a_budget_as_budget_limited() {
    // 状态迁移不核对用量：调用方在确认预算用完之后再调用。设有预算的进行中目标转为
    // `budget_limited`，用量和评估记录保持不变。
    let mut goal = sample_goal_with_status(GoalStatus::Active);
    goal.tokens_used = 1_020;
    goal.turns_evaluated = 3;
    let service = service_holding(goal.clone());
    let limited = service
        .apply(&"s".into(), StatusAction::BudgetReached)
        .await
        .unwrap()
        .expect("reaching the budget keeps the goal");
    // 改动的只有状态和版本号（另加写入时更新的更新时间）。
    let mut expected = goal.clone();
    expected.status = GoalStatus::BudgetLimited;
    expected.revision += 1;
    expected.updated_at = limited.updated_at;
    assert_eq!(limited, expected);

    // 没有预算的目标不会因预算用完而停下。
    let mut unbudgeted = sample_goal_with_status(GoalStatus::Active);
    unbudgeted.token_budget = None;
    let service = service_holding(unbudgeted);
    assert_eq!(
        service
            .apply(&"s".into(), StatusAction::BudgetReached)
            .await
            .unwrap_err(),
        GoalError::Rejected(Rejection::NoBudget)
    );
    assert_eq!(
        service.get(&"s".into()).await.unwrap().unwrap().status,
        GoalStatus::Active
    );
}

#[tokio::test]
async fn apply_accepts_each_change_that_stops_an_active_goal() {
    // 用户中断、运行失败或停止、连续空转熔断：都让进行中的目标转为暂停，只写入一次。
    for action in [
        StatusAction::Interrupted,
        StatusAction::RunFailedOrStopped,
        StatusAction::CircuitBroken,
    ] {
        let service = service_with_goal_of_status(GoalStatus::Active);
        let goal = service
            .apply(&"s".into(), action)
            .await
            .unwrap_or_else(|error| panic!("{action:?} stops an active goal: {error:?}"))
            .expect("stopping keeps the goal");
        assert_eq!(goal.status, GoalStatus::Paused, "{action:?}");
        assert_eq!(goal.revision, 2, "{action:?}");
        assert_eq!(
            service.get(&"s".into()).await.unwrap().unwrap().status,
            GoalStatus::Paused,
            "{action:?} is persisted"
        );
    }
}

#[tokio::test]
async fn apply_rejects_a_change_that_does_not_fit_the_current_state_and_writes_nothing() {
    let meta = FakeSessionMeta::new();
    let service = service_with(meta.clone());
    service
        .set(&"s".into(), "迁移到 Y", None, false)
        .await
        .unwrap();
    // 进行中的目标不能恢复；它的预算还没有用完，也不能转为预算触顶。被拒绝时不写入。
    for (action, reason) in [
        (StatusAction::Resume, Rejection::NotPaused),
        (StatusAction::BudgetReached, Rejection::NoBudget),
    ] {
        assert_eq!(
            service.apply(&"s".into(), action).await.unwrap_err(),
            GoalError::Rejected(reason),
            "{action:?} is rejected"
        );
    }
    assert_eq!(meta.writes(), 1, "only the goal creation was written");
    assert_eq!(service.get(&"s".into()).await.unwrap().unwrap().revision, 1);
}

#[tokio::test]
async fn apply_rejects_every_change_when_there_is_no_goal_and_writes_nothing() {
    let meta = FakeSessionMeta::new();
    let service = service_with(meta.clone());
    for action in [
        StatusAction::Pause,
        StatusAction::Resume,
        StatusAction::Interrupted,
        StatusAction::RunFailedOrStopped,
        StatusAction::BudgetReached,
        StatusAction::CircuitBroken,
    ] {
        assert_eq!(
            service.apply(&"s".into(), action).await.unwrap_err(),
            GoalError::Rejected(Rejection::NoGoal),
            "{action:?} needs a goal"
        );
    }
    assert_eq!(meta.writes(), 0);
    assert!(!meta.was_deleted(PLUGIN, GOAL_KEY), "nothing is deleted");
    assert!(service.get(&"s".into()).await.unwrap().is_none());
}

#[tokio::test]
async fn apply_never_deletes_the_goal_so_a_rejected_write_leaves_it_in_place() {
    // 状态变化只改状态，不删除目标：写入失败时目标保持原样，并如实报告写入错误。
    let meta = FakeSessionMeta::new().with_goal(&json_of(&sample_goal()));
    let service = service_with(meta.clone());
    meta.close();
    assert!(matches!(
        service
            .apply(&"s".into(), StatusAction::Interrupted)
            .await
            .unwrap_err(),
        GoalError::Store(StoreError::NotActive)
    ));
    assert_eq!(
        service.get(&"s".into()).await.unwrap().unwrap().status,
        GoalStatus::Active
    );
}

#[tokio::test]
async fn apply_only_changes_the_status_of_the_existing_goal() {
    // `apply` 能做的只有一件事：改动会话里现有目标的状态。它不会创建目标、不会替换目标，也
    // 不会删除目标。创建、替换、清除各有自己的入口，它们还要处理标识、时间戳、待替换记录和
    // 进程内的状态；这里确认经由 `apply` 不会绕过那些入口。
    let meta = FakeSessionMeta::new();
    let service = service_with(meta.clone());
    for action in [
        StatusAction::Pause,
        StatusAction::Resume,
        StatusAction::Interrupted,
        StatusAction::RunFailedOrStopped,
        StatusAction::BudgetReached,
        StatusAction::CircuitBroken,
    ] {
        assert_eq!(
            service.apply(&"s".into(), action).await.unwrap_err(),
            GoalError::Rejected(Rejection::NoGoal),
            "{action:?} never creates a goal"
        );
    }
    assert!(meta.value(PLUGIN, GOAL_KEY).is_none());
    assert_eq!(meta.writes(), 0, "nothing is written without a goal");

    // 有目标时，改动只落在状态上：目标的标识、文本、用量和评估记录都保持不变。
    let meta = FakeSessionMeta::new();
    let service = service_with(meta.clone());
    service
        .set(&"s".into(), "迁移到 Y", Some(1_000), false)
        .await
        .unwrap();
    let before = service
        .get(&"s".into())
        .await
        .unwrap()
        .expect("the goal exists");
    let paused = service
        .apply(&"s".into(), StatusAction::Pause)
        .await
        .unwrap()
        .expect("pausing keeps the goal");
    // 改动的只有状态和版本号（另加写入时更新的更新时间）。
    let mut expected = before.clone();
    expected.status = GoalStatus::Paused;
    expected.revision += 1;
    expected.updated_at = paused.updated_at;
    assert_eq!(paused, expected);
    // 目标还在，没有被替换成新的，也没有被删除。
    let stored = service
        .get(&"s".into())
        .await
        .unwrap()
        .expect("the goal stays");
    assert_eq!(stored.goal_id, before.goal_id);
    assert_eq!(stored.objective, "迁移到 Y");
    assert!(!meta.was_deleted(PLUGIN, GOAL_KEY));
    assert!(
        meta.value(PLUGIN, PENDING_KEY).is_none(),
        "no record is created"
    );

    // 会话里有一条待替换记录时，`apply` 不动它：待替换记录只由替换的入口处理（确认之后清除，
    // 或者由新建目标顺手清掉）。
    let meta = FakeSessionMeta::new();
    let service = service_with(meta.clone());
    service
        .set(&"s".into(), "迁移到 Y", None, false)
        .await
        .unwrap();
    service
        .set(&"s".into(), "新目标", None, false)
        .await
        .unwrap();
    let record = meta
        .value(PLUGIN, PENDING_KEY)
        .expect("the replacement request is recorded");
    service
        .apply(&"s".into(), StatusAction::Interrupted)
        .await
        .unwrap();
    assert_eq!(
        meta.value(PLUGIN, PENDING_KEY),
        Some(record),
        "a status change leaves the pending replacement alone"
    );
    assert!(!meta.was_deleted(PLUGIN, PENDING_KEY));
}

// ---------------------------------------------------------------------------
// 模型工具的写入入口与评估结论的写入
// ---------------------------------------------------------------------------

use codeagent_plugin_execution_plans::goal::evaluation::{
    Evaluation, Verdict, apply_evaluation, apply_evaluation_failure,
};
use codeagent_plugin_execution_plans::goal::service::Outcome;
use codeagent_plugin_execution_plans::goal::state::GoalAction;
use codeagent_plugin_execution_plans::goal::state::transition;

#[tokio::test]
async fn mark_model_update_declares_the_goal_complete() {
    let service = service_with_goal("迁移到 Y");
    let goal = service
        .mark_model_update(&"s".into(), 1, GoalAction::DeclareComplete)
        .await
        .unwrap();
    assert_eq!(goal.status, GoalStatus::Complete);
    assert_eq!(goal.revision, 2);
}

#[tokio::test]
async fn mark_model_update_pauses_the_goal_and_remembers_the_reason() {
    let service = service_with_goal("迁移到 Y");
    let goal = service
        .mark_model_update(
            &"s".into(),
            1,
            GoalAction::RequestPause {
                reason: "需要凭据".into(),
            },
        )
        .await
        .unwrap();
    assert_eq!(goal.status, GoalStatus::Paused);
    assert_eq!(
        service.pause_requested_in_run(&"s".into()).as_deref(),
        Some("需要凭据")
    );
}

#[tokio::test]
async fn a_pause_request_is_read_once() {
    // 读取即清除：同一次暂停请求不会被验证两次。
    let service = service_with_goal("迁移到 Y");
    service.set_pause_requested_in_run(&"s".into(), "需要凭据");
    assert_eq!(
        service.pause_requested_in_run(&"s".into()).as_deref(),
        Some("需要凭据")
    );
    assert_eq!(service.pause_requested_in_run(&"s".into()), None);
}

#[tokio::test]
async fn declaring_completion_leaves_no_pause_request_behind() {
    let service = service_with_goal("迁移到 Y");
    service
        .mark_model_update(&"s".into(), 1, GoalAction::DeclareComplete)
        .await
        .unwrap();
    assert_eq!(service.pause_requested_in_run(&"s".into()), None);
}

#[tokio::test]
async fn a_failed_pause_request_leaves_no_pause_request_behind() {
    // 写入没有成功（这里因为版本号不符），不能留下“模型请求了暂停”的记录：目标没有暂停，这条
    // 记录会让下一次询问去验证一次没有发生的暂停。
    let service = service_with_goal("迁移到 Y");
    let error = service
        .mark_model_update(
            &"s".into(),
            9,
            GoalAction::RequestPause {
                reason: "需要凭据".into(),
            },
        )
        .await
        .unwrap_err();
    assert_eq!(error, GoalError::Rejected(Rejection::Stale));
    assert_eq!(service.pause_requested_in_run(&"s".into()), None);
}

#[tokio::test]
async fn mark_model_update_rejects_what_the_model_may_not_do() {
    // 模型只能声明完成和请求暂停（设计 8.1 节）：恢复、暂停、替换、清除都不是模型能做的操作。
    let service = service_with_goal("迁移到 Y");
    for action in [
        GoalAction::Pause,
        GoalAction::Resume,
        GoalAction::Clear,
        GoalAction::EvaluationPassed,
    ] {
        assert_eq!(
            service
                .mark_model_update(&"s".into(), 1, action)
                .await
                .unwrap_err(),
            GoalError::Rejected(Rejection::NotActive),
            "the model may not do this"
        );
    }
    assert_eq!(
        service.get(&"s".into()).await.unwrap().unwrap().revision,
        1,
        "nothing is written"
    );
}

#[tokio::test]
async fn mark_model_update_requires_the_revision_the_caller_read() {
    let service = service_with_goal("迁移到 Y");
    assert_eq!(
        service
            .mark_model_update(&"s".into(), 9, GoalAction::DeclareComplete)
            .await
            .unwrap_err(),
        GoalError::Rejected(Rejection::Stale)
    );
    assert_eq!(
        service.get(&"s".into()).await.unwrap().unwrap().status,
        GoalStatus::Active
    );
}

#[tokio::test]
async fn mark_model_update_reports_a_goal_changed_by_someone_else() {
    // 写入之后重读，发现目标被别人覆盖：本次变更没有生效。
    let meta = FakeSessionMeta::new().with_goal(&json_of(&sample_goal()));
    let service = service_with(meta.clone());
    let mut other = sample_goal();
    other.revision = 5;
    other.objective = "别人改过的目标".into();
    meta.overwrite_on_next_write(json_of(&other));
    assert!(matches!(
        service
            .mark_model_update(&"s".into(), 1, GoalAction::DeclareComplete)
            .await
            .unwrap_err(),
        GoalError::Store(StoreError::Overwritten)
    ));
    assert_eq!(
        service.get(&"s".into()).await.unwrap().unwrap().objective,
        "别人改过的目标"
    );
}

#[tokio::test]
async fn mark_model_update_on_a_paused_goal_is_rejected() {
    let service = service_with_goal_of_status(GoalStatus::Paused);
    assert_eq!(
        service
            .mark_model_update(&"s".into(), 1, GoalAction::DeclareComplete)
            .await
            .unwrap_err(),
        GoalError::Rejected(Rejection::NotActive)
    );
}

#[tokio::test]
async fn clearing_the_in_memory_state_forgets_the_pause_request() {
    // 插件代次退出时清空进程内状态（设计 10.5.2 节）：暂停请求的记录也在其中。
    let service = service_with_goal("迁移到 Y");
    service.set_pause_requested_in_run(&"s".into(), "需要凭据");
    service.clear_in_memory_state();
    assert_eq!(service.pause_requested_in_run(&"s".into()), None);
}

#[tokio::test]
async fn record_writes_the_applied_verdict_with_the_time_of_the_service_clock() {
    // 评估的时间戳由业务接口取时钟得到，纯函数不读时钟。
    let clock = Arc::new(support::FakeClock::starting_at(1_234));
    let meta =
        FakeSessionMeta::new().with_goal(&json_of(&sample_goal_with_status(GoalStatus::Complete)));
    let service = GoalService::new(meta_service(meta)).with_clock(clock as Arc<dyn Clock>);
    let outcome = service
        .record(&"s".into(), 1, |goal, now_ms| {
            // 这里只用 `transition` 改状态；评估的时间由真正的纯函数记录，见 `goal_evaluation`。
            assert_eq!(now_ms, 1_234);
            transition(Some(&goal), GoalAction::EvaluationBlocked).applied()
        })
        .await
        .unwrap();
    let Outcome::Written(written) = outcome else {
        panic!("the blocked verdict is written");
    };
    assert_eq!(written.status, GoalStatus::Paused);
    assert_eq!(written.revision, 2);
}

#[tokio::test]
async fn record_reports_a_verdict_that_does_not_apply_to_the_goal() {
    // 目标已经不是等待评估的状态（这里是进行中）：评估的结论对它不成立，目标不被改动。这里用
    // 生产代码传给 `record` 的那个纯函数。
    let service = service_with_goal("迁移到 Y");
    let evaluation = Evaluation {
        verdict: Verdict::Satisfied,
        reason: "都通过了".into(),
    };
    let outcome = service
        .record(&"s".into(), 1, |goal, now_ms| {
            apply_evaluation(goal, &evaluation, now_ms)
        })
        .await
        .unwrap();
    assert_eq!(outcome, Outcome::Unchanged);
    let current = service.get(&"s".into()).await.unwrap().unwrap();
    assert_eq!(current.revision, 1, "nothing is written");
    assert_eq!(current.status, GoalStatus::Active);
}

#[tokio::test]
async fn record_requires_the_revision_the_caller_read() {
    let service = service_with_goal_of_status(GoalStatus::Complete);
    assert_eq!(
        service
            .record(&"s".into(), 9, |goal, _| {
                transition(Some(&goal), GoalAction::EvaluationBlocked).applied()
            })
            .await
            .unwrap_err(),
        GoalError::Rejected(Rejection::Stale)
    );
}

#[tokio::test]
async fn record_on_a_session_without_a_goal_is_rejected() {
    let service = service_with(FakeSessionMeta::new());
    assert_eq!(
        service
            .record(&"s".into(), 1, |goal, _| {
                transition(Some(&goal), GoalAction::EvaluationBlocked).applied()
            })
            .await
            .unwrap_err(),
        GoalError::Rejected(Rejection::NoGoal)
    );
}

#[tokio::test]
async fn record_persists_the_unwritten_usage_together_with_the_verdict() {
    // 还没有写入的用量随这次写入一起落盘：目标被整体替换，不带上的话这部分用量就丢了。
    let meta =
        FakeSessionMeta::new().with_goal(&json_of(&sample_goal_with_status(GoalStatus::Complete)));
    let service = service_with(meta.clone());
    service.add_usage(&"s".into(), 100, 0, None).await.unwrap();
    assert_eq!(meta.writes(), 0, "usage below the threshold is not written");
    service
        .record(&"s".into(), 1, |goal, _| {
            transition(Some(&goal), GoalAction::EvaluationPassed).applied()
        })
        .await
        .unwrap();
    let stored: Goal = serde_json::from_value(meta.value(PLUGIN, GOAL_KEY).unwrap()).unwrap();
    assert_eq!(stored.tokens_used, 100);
    assert_eq!(stored.status, GoalStatus::Complete);
}

// ---------------------------------------------------------------------------
// 连续空转的轮数何时清零（设计 7.5.2 节）
// ---------------------------------------------------------------------------

/// 把会话里目标的连续空转轮数记成 `rounds`。
///
/// 连续空转的轮数只在进程内保留；续推监听器经 `revise` 更新它，这里做的是同一次写入。
async fn set_idle_rounds(service: &GoalService, rounds: u32) {
    let revision = service.get(&"s".into()).await.unwrap().unwrap().revision;
    service
        .revise(&"s".into(), revision, |goal| goal.idle_rounds = rounds)
        .await
        .unwrap();
}

async fn idle_rounds(service: &GoalService) -> u32 {
    service
        .get(&"s".into())
        .await
        .unwrap()
        .expect("the goal is still there")
        .idle_rounds
}

#[tokio::test]
async fn resuming_a_paused_goal_clears_the_idle_count() {
    // 设计 7.5.2 节的“用户恢复目标”。
    let service = service_with_goal_of_status(GoalStatus::Paused);
    set_idle_rounds(&service, 2).await;
    let resumed = service.resume(&"s".into()).await.unwrap();
    assert_eq!(resumed.status, GoalStatus::Active);
    assert_eq!(resumed.idle_rounds, 0);
    assert_eq!(idle_rounds(&service).await, 0);
}

#[tokio::test]
async fn raising_the_budget_of_a_budget_limited_goal_clears_the_idle_count() {
    // 设计 7.5.2 节的“用户恢复目标”：预算触顶的目标在预算提高之后回到进行中，也算恢复。
    let service = service_holding(budget_limited_goal());
    set_idle_rounds(&service, 2).await;
    let resumed = service
        .set_budget(&"s".into(), Some(5_000))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(resumed.status, GoalStatus::Active);
    assert_eq!(resumed.idle_rounds, 0);
    assert_eq!(idle_rounds(&service).await, 0);
}

#[tokio::test]
async fn a_rejected_completion_that_returns_the_goal_to_active_keeps_the_idle_count() {
    // 评估未通过让目标从 complete 回到 active。这不是用户恢复目标，连续空转不清零：清零的话，
    // 模型每轮都声明完成又每轮被拒绝时，连续空转永远到不了上限（设计 7.5.2 节的清零条件里没有
    // “评估未通过”）。
    let service = service_with_goal_of_status(GoalStatus::Complete);
    set_idle_rounds(&service, 2).await;
    let evaluation = Evaluation {
        verdict: Verdict::NotSatisfied,
        reason: "测试尚未通过".into(),
    };
    let Outcome::Written(written) = service
        .record(&"s".into(), 2, |goal, now_ms| {
            apply_evaluation(goal, &evaluation, now_ms)
        })
        .await
        .unwrap()
    else {
        panic!("the rejected completion is written");
    };
    assert_eq!(written.status, GoalStatus::Active);
    assert_eq!(written.idle_rounds, 2, "the idle count is kept");
    assert_eq!(idle_rounds(&service).await, 2);
}

#[tokio::test]
async fn a_failed_evaluation_that_returns_the_goal_to_active_keeps_the_idle_count() {
    // 评估失败同样让目标从 complete 回到 active，连续空转也不清零。
    let service = service_with_goal_of_status(GoalStatus::Complete);
    set_idle_rounds(&service, 2).await;
    let outcome = service
        .record(&"s".into(), 2, apply_evaluation_failure)
        .await
        .unwrap();
    let Outcome::Written(written) = outcome else {
        panic!("the failed evaluation is written");
    };
    assert_eq!(written.status, GoalStatus::Active);
    assert_eq!(written.idle_rounds, 2, "the idle count is kept");
    assert_eq!(idle_rounds(&service).await, 2);
}

#[tokio::test]
async fn a_passed_evaluation_clears_the_idle_count() {
    // 设计 7.5.2 节的“评估通过”。
    let service = service_with_goal_of_status(GoalStatus::Complete);
    set_idle_rounds(&service, 2).await;
    let evaluation = Evaluation {
        verdict: Verdict::Satisfied,
        reason: "都通过了".into(),
    };
    let outcome = service
        .record(&"s".into(), 2, |goal, now_ms| {
            apply_evaluation(goal, &evaluation, now_ms)
        })
        .await
        .unwrap();
    let Outcome::Written(written) = outcome else {
        panic!("the passed evaluation is written");
    };
    assert_eq!(written.status, GoalStatus::Complete);
    assert_eq!(written.idle_rounds, 0);
    assert_eq!(idle_rounds(&service).await, 0);
}

#[tokio::test]
async fn modifying_an_active_goal_clears_the_idle_count() {
    // 设计 7.5.2 节的“目标被修改”：用户重新提交同一个目标。目标一直是进行中的，没有发生状态
    // 变化，清零要由这条入口自己负责。
    let service = service_with_goal("迁移到 Y");
    set_idle_rounds(&service, 2).await;
    let SetOutcome::Updated(updated) = service
        .set(&"s".into(), "迁移到 Y", Some(5_000), false)
        .await
        .unwrap()
    else {
        panic!("re-submitting the same objective updates the goal");
    };
    assert_eq!(updated.status, GoalStatus::Active);
    assert_eq!(updated.idle_rounds, 0);
    assert_eq!(idle_rounds(&service).await, 0);
}

#[tokio::test]
async fn changing_the_budget_keeps_the_idle_count() {
    // 只改预算不是重新提交目标：与两个连续计数一样（见
    // `changing_the_budget_does_not_reset_the_counters`），连续空转的轮数保持不变。
    let service = service_with_goal("迁移到 Y");
    set_idle_rounds(&service, 2).await;
    let updated = service
        .set_budget(&"s".into(), Some(5_000))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(updated.idle_rounds, 2);
    assert_eq!(idle_rounds(&service).await, 2);
}

/// 一次状态迁移成立时得到的目标；被拒绝时让测试失败。
trait Applied {
    fn applied(self) -> Goal;
}

impl Applied for codeagent_plugin_execution_plans::goal::state::GoalTransition {
    fn applied(self) -> Goal {
        match self {
            Self::Applied(goal) => goal.expect("the verdict never deletes the goal"),
            Self::Rejected(reason) => panic!("the transition is rejected: {reason:?}"),
        }
    }
}
