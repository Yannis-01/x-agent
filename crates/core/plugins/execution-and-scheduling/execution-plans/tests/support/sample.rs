use codeagent_plugin_execution_plans::goal::state::{Goal, GoalStatus};

/// 一个进行中的目标，`revision` 为 1，预算 1000。
pub fn sample_goal() -> Goal {
    sample_goal_with_status(GoalStatus::Active)
}

pub fn sample_goal_with_status(status: GoalStatus) -> Goal {
    Goal {
        thread_id: "s".into(),
        goal_id: "g1".into(),
        objective: "迁移到 Y".into(),
        status,
        token_budget: Some(1000),
        checkpoint_policy: None,
        tokens_used: 0,
        time_used_seconds: 0,
        turns_evaluated: 0,
        consecutive_completion_rejections: Some(0),
        consecutive_evaluation_failures: Some(0),
        latest_evaluation: None,
        created_at: 1,
        updated_at: 1,
        revision: 1,
        pause_reason: None,
        idle_rounds: 0,
    }
}
