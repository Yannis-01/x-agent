//! goal 的状态迁移：一个纯函数。
//!
//! 输入是当前目标和一个操作，输出是新的目标、目标的删除，或一个拒绝理由。这里不读取时钟、
//! 不访问存储，也不调用模型。
//!
//! # 约定
//!
//! - [`GoalTransition::Applied`] (`Some(goal)`)：目标在这次操作之后的新状态。每次得到它时
//!   `revision` 比原来加一；新建或替换得到的目标从 1 开始。
//! - [`GoalTransition::Applied`] (`None`)：目标被删除。
//! - [`GoalTransition::Rejected`] (`reason`)：操作对当前状态不成立，目标不变。
//!
//! `created_at` 与 `updated_at` 由调用方在写入之前填入，本模块不读取时钟。

use context_management_contracts::transcript::transcript::{
    GoalCheckpointPolicy, GoalLatestEvaluation,
};
use serde::{Deserialize, Serialize};

/// 目标文本允许的最大字符数。
pub const OBJECTIVE_MAX_CHARS: usize = 4_000;

/// 内部使用的目标对象。
///
/// 字段与契约里的 `ThreadGoal` 相同，另加 [`Goal::revision`]（并发控制用的版本号）和两个只在
/// 进程内保留的字段 [`Goal::pause_reason`]、[`Goal::idle_rounds`]。
///
/// 相等比较逐字段进行，包括 [`Goal::updated_at`] 与 [`Goal::revision`]：两个目标相等，意味着它们
/// 是同一份记录的同一个版本。
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Goal {
    /// 所属会话。
    pub thread_id: String,
    /// 目标的标识。替换目标时生成新的标识。
    pub goal_id: String,
    /// 目标文本。
    pub objective: String,
    /// 状态。
    pub status: GoalStatus,
    /// token 预算。
    pub token_budget: Option<u64>,
    /// 是否在阶段边界暂停。
    pub checkpoint_policy: Option<GoalCheckpointPolicy>,
    /// 已用 token。
    pub tokens_used: u64,
    /// 已用时长（秒）。
    pub time_used_seconds: u64,
    /// 评估次数。
    pub turns_evaluated: u32,
    /// 连续“声明完成但被拒绝”的次数。
    pub consecutive_completion_rejections: Option<u32>,
    /// 连续“评估失败”的次数。
    pub consecutive_evaluation_failures: Option<u32>,
    /// 最近一次评估的结果、理由和时间。
    pub latest_evaluation: Option<GoalLatestEvaluation>,
    /// 创建时间（毫秒）。
    pub created_at: u64,
    /// 更新时间（毫秒）。
    pub updated_at: u64,
    /// 目标的版本号：每次写入加一，用于并发控制。
    #[serde(default)]
    pub revision: u64,
    /// 模型请求暂停时给出的理由。只在进程内保留，不持久化。
    #[serde(skip)]
    pub pause_reason: Option<String>,
    /// 连续空转的轮数，只用于熔断判定。只在进程内保留，不持久化。
    #[serde(skip)]
    pub idle_rounds: u32,
}

// 契约里的 `GoalCheckpointPolicy` 与 `GoalLatestEvaluation` 只派生了 `Debug, Clone, Serialize,
// Deserialize`，没有相等比较。本 crate 不能修改契约，所以在这里按字段比较，让 `Goal` 及包含它的
// `GoalTransition` 可以用 `assert_eq!` 比较。

impl PartialEq for Goal {
    fn eq(&self, other: &Self) -> bool {
        self.thread_id == other.thread_id
            && self.goal_id == other.goal_id
            && self.objective == other.objective
            && self.status == other.status
            && self.token_budget == other.token_budget
            && self.checkpoint_policy.as_ref().map(policy_key)
                == other.checkpoint_policy.as_ref().map(policy_key)
            && self.tokens_used == other.tokens_used
            && self.time_used_seconds == other.time_used_seconds
            && self.turns_evaluated == other.turns_evaluated
            && self.consecutive_completion_rejections == other.consecutive_completion_rejections
            && self.consecutive_evaluation_failures == other.consecutive_evaluation_failures
            && self.latest_evaluation.as_ref().map(evaluation_key)
                == other.latest_evaluation.as_ref().map(evaluation_key)
            && self.created_at == other.created_at
            && self.updated_at == other.updated_at
            && self.revision == other.revision
            && self.pause_reason == other.pause_reason
            && self.idle_rounds == other.idle_rounds
    }
}

impl Eq for Goal {}

/// 检查点策略的比较大键：它的两个字段。
type PolicyKey<'a> = (&'a bool, &'a str);

fn policy_key(policy: &GoalCheckpointPolicy) -> PolicyKey<'_> {
    (&policy.stage_boundary_pause, policy.source.as_str())
}

/// 最近一次评估的比较大键：它的三个字段。
type EvaluationKey<'a> = (&'a str, &'a str, u64);

fn evaluation_key(evaluation: &GoalLatestEvaluation) -> EvaluationKey<'_> {
    (
        evaluation.result.as_str(),
        evaluation.reason.as_str(),
        evaluation.evaluated_at,
    )
}

/// goal 的状态，与契约里的 `ThreadGoalStatus` 取值相同。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum GoalStatus {
    /// 进行中。
    Active,
    /// 已暂停：用户暂停、模型请求暂停并通过验证、评估判定阻塞、熔断。
    Paused,
    /// token 预算用完。
    BudgetLimited,
    /// 评估判定达成。
    Complete,
}

/// 作用在目标上的一个操作。
///
/// 相等比较时，检查点策略按它的两个字段比较（原因见 [`Goal`] 上的说明）。
#[derive(Clone, Debug)]
pub enum GoalAction {
    /// 创建目标。
    Create {
        /// 目标文本。
        objective: String,
        /// token 预算。
        token_budget: Option<u64>,
        /// 是否在阶段边界暂停。
        checkpoint_policy: Option<GoalCheckpointPolicy>,
    },
    /// 用户暂停。
    Pause,
    /// 用户恢复。
    Resume,
    /// 模型声明完成。
    DeclareComplete,
    /// 评估通过。
    EvaluationPassed,
    /// 评估未通过。
    EvaluationFailed,
    /// 评估判定阻塞。
    EvaluationBlocked,
    /// 模型请求暂停。
    RequestPause {
        /// 暂停的理由。
        reason: String,
    },
    /// 暂停验证通过。
    PauseAccepted,
    /// 暂停验证未通过。
    PauseRejected,
    /// 预算用完。
    BudgetReached,
    /// 熔断：连续拒绝、连续评估失败或连续空转达到上限。
    CircuitBroken,
    /// 用户中断。
    Interrupted,
    /// Run 失败或停止。
    RunFailedOrStopped,
    /// 替换目标（用户已确认）。
    Replace {
        /// 新的目标文本。
        objective: String,
        /// token 预算。
        token_budget: Option<u64>,
        /// 是否在阶段边界暂停。
        checkpoint_policy: Option<GoalCheckpointPolicy>,
    },
    /// 清除目标。
    Clear,
}

impl PartialEq for GoalAction {
    fn eq(&self, other: &Self) -> bool {
        // 带字段的三种操作逐字段比较；其余操作不带字段，同一个变体即相等，不同的变体不相等。
        match (self, other) {
            (
                GoalAction::Create {
                    objective: left_objective,
                    token_budget: left_budget,
                    checkpoint_policy: left_policy,
                },
                GoalAction::Create {
                    objective: right_objective,
                    token_budget: right_budget,
                    checkpoint_policy: right_policy,
                },
            )
            | (
                GoalAction::Replace {
                    objective: left_objective,
                    token_budget: left_budget,
                    checkpoint_policy: left_policy,
                },
                GoalAction::Replace {
                    objective: right_objective,
                    token_budget: right_budget,
                    checkpoint_policy: right_policy,
                },
            ) => {
                left_objective == right_objective
                    && left_budget == right_budget
                    && same_policy(left_policy, right_policy)
            }
            (
                GoalAction::RequestPause { reason: left },
                GoalAction::RequestPause { reason: right },
            ) => left == right,
            (GoalAction::Pause, GoalAction::Pause)
            | (GoalAction::Resume, GoalAction::Resume)
            | (GoalAction::DeclareComplete, GoalAction::DeclareComplete)
            | (GoalAction::EvaluationPassed, GoalAction::EvaluationPassed)
            | (GoalAction::EvaluationFailed, GoalAction::EvaluationFailed)
            | (GoalAction::EvaluationBlocked, GoalAction::EvaluationBlocked)
            | (GoalAction::PauseAccepted, GoalAction::PauseAccepted)
            | (GoalAction::PauseRejected, GoalAction::PauseRejected)
            | (GoalAction::BudgetReached, GoalAction::BudgetReached)
            | (GoalAction::CircuitBroken, GoalAction::CircuitBroken)
            | (GoalAction::Interrupted, GoalAction::Interrupted)
            | (GoalAction::RunFailedOrStopped, GoalAction::RunFailedOrStopped)
            | (GoalAction::Clear, GoalAction::Clear) => true,
            _ => false,
        }
    }
}

impl Eq for GoalAction {}

/// 两个检查点策略是否相同：都为空，或两个字段都相等。
fn same_policy(left: &Option<GoalCheckpointPolicy>, right: &Option<GoalCheckpointPolicy>) -> bool {
    left.as_ref().map(policy_key) == right.as_ref().map(policy_key)
}

/// 一次状态迁移的结果。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GoalTransition {
    /// 操作成立。`Some` 是目标的新状态，`None` 表示目标被删除。
    Applied(Option<Goal>),
    /// 操作被拒绝，目标不变。
    Rejected(Rejection),
}

/// 操作被拒绝的理由。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Rejection {
    /// 创建目标时，会话里已有一个未完成的目标。
    UnfinishedGoalExists,
    /// 操作要求目标存在，但会话里没有目标。
    NoGoal,
    /// 操作要求目标处于进行中（`active`）状态。
    NotActive,
    /// 操作要求目标处于暂停状态。
    NotPaused,
    /// 操作只对已声明完成（`complete`）的目标成立。
    NotComplete,
    /// 操作对已经完成（`complete`）的目标不成立。
    AlreadyComplete,
    /// 操作要求目标设有 token 预算，而目标没有预算。
    NoBudget,
    /// 恢复一个预算触顶的目标，但预算没有提高也没有清除。
    BudgetNotRaised,
    /// 目标文本去掉首尾空白后为空。
    EmptyObjective,
    /// 目标文本超过允许的最大长度。
    ObjectiveTooLong,
    /// 模型请求暂停时没有给出理由。
    MissingPauseReason,
    /// 读到的目标已经不是调用方据以计算的那个版本：期间被别的写入方改过，本次变更没有生效。
    Stale,
}

/// 计算一次状态迁移。
///
/// 规则见设计 5.3 节的状态表。返回 [`GoalTransition::Applied`] (`Some(_)`) 时，新目标的 `revision`
/// 比原来加一（新建或替换的目标为 1）。
///
/// # 只改状态的操作
///
/// [`GoalAction::EvaluationBlocked`]、[`GoalAction::CircuitBroken`]、[`GoalAction::PauseAccepted`]
/// 和 [`GoalAction::PauseRejected`] 只改目标的状态，这是有意的，不是遗漏：
///
/// - 状态表对这四个操作只规定了结果状态。
/// - 它们对应的评估次数、两个连续计数和最近一次评估结果，由后续加入的评估辅助函数更新（设计
///   5.3.1 节）。那几个函数会收到评估的理由和时间；这四个操作既不带理由也不带时间，而本函数
///   不读取时钟。
pub fn transition(current: Option<&Goal>, action: GoalAction) -> GoalTransition {
    match action {
        GoalAction::Create {
            objective,
            token_budget,
            checkpoint_policy,
        } => create(current, &objective, token_budget, checkpoint_policy),
        GoalAction::Replace {
            objective,
            token_budget,
            checkpoint_policy,
        } => replace(current, &objective, token_budget, checkpoint_policy),
        GoalAction::Pause => from_active(current, GoalStatus::Paused),
        GoalAction::Resume => resume(current),
        GoalAction::DeclareComplete => from_active(current, GoalStatus::Complete),
        GoalAction::EvaluationPassed => evaluation_passed(current),
        GoalAction::EvaluationFailed => evaluation_failed(current),
        GoalAction::EvaluationBlocked => from_active_or_complete(current, GoalStatus::Paused),
        GoalAction::RequestPause { reason } => request_pause(current, &reason),
        GoalAction::PauseAccepted => from_paused(current, GoalStatus::Paused),
        GoalAction::PauseRejected => from_paused(current, GoalStatus::Active),
        GoalAction::BudgetReached => budget_reached(current),
        GoalAction::CircuitBroken => from_active_or_complete(current, GoalStatus::Paused),
        GoalAction::Interrupted => from_active_or_complete(current, GoalStatus::Paused),
        GoalAction::RunFailedOrStopped => from_active_or_complete(current, GoalStatus::Paused),
        GoalAction::Clear => clear(current),
    }
}

fn create(
    current: Option<&Goal>,
    objective: &str,
    token_budget: Option<u64>,
    checkpoint_policy: Option<GoalCheckpointPolicy>,
) -> GoalTransition {
    if let Some(rejection) = objective_rejection(objective) {
        return GoalTransition::Rejected(rejection);
    }
    // 会话里已有一个未完成的目标时不能新建；上一个目标已经完成则可以接着建新的。
    if current.is_some_and(|goal| goal.status != GoalStatus::Complete) {
        return GoalTransition::Rejected(Rejection::UnfinishedGoalExists);
    }
    let thread_id = current.map_or_else(String::new, |goal| goal.thread_id.clone());
    GoalTransition::Applied(Some(fresh_goal(
        thread_id,
        objective,
        token_budget,
        checkpoint_policy,
    )))
}

fn replace(
    current: Option<&Goal>,
    objective: &str,
    token_budget: Option<u64>,
    checkpoint_policy: Option<GoalCheckpointPolicy>,
) -> GoalTransition {
    let Some(goal) = current else {
        return GoalTransition::Rejected(Rejection::NoGoal);
    };
    // 已完成的目标没有可替换的内容：这时应当新建，而不是替换。
    if goal.status == GoalStatus::Complete {
        return GoalTransition::Rejected(Rejection::AlreadyComplete);
    }
    if let Some(rejection) = objective_rejection(objective) {
        return GoalTransition::Rejected(rejection);
    }
    GoalTransition::Applied(Some(fresh_goal(
        goal.thread_id.clone(),
        objective,
        token_budget,
        checkpoint_policy,
    )))
}

/// 目标文本不合规时返回拒绝理由。
fn objective_rejection(objective: &str) -> Option<Rejection> {
    if objective.trim().is_empty() {
        Some(Rejection::EmptyObjective)
    } else if objective.chars().count() > OBJECTIVE_MAX_CHARS {
        Some(Rejection::ObjectiveTooLong)
    } else {
        None
    }
}

/// 构造一个全新的目标：新的标识，各项计数清零，状态为进行中。
///
/// 两个时间戳留给调用方填写。
fn fresh_goal(
    thread_id: String,
    objective: &str,
    token_budget: Option<u64>,
    checkpoint_policy: Option<GoalCheckpointPolicy>,
) -> Goal {
    Goal {
        thread_id,
        goal_id: uuid::Uuid::new_v4().to_string(),
        objective: objective.to_owned(),
        status: GoalStatus::Active,
        token_budget,
        checkpoint_policy,
        tokens_used: 0,
        time_used_seconds: 0,
        turns_evaluated: 0,
        consecutive_completion_rejections: Some(0),
        consecutive_evaluation_failures: Some(0),
        latest_evaluation: None,
        created_at: 0,
        updated_at: 0,
        revision: 1,
        pause_reason: None,
        idle_rounds: 0,
    }
}

fn resume(current: Option<&Goal>) -> GoalTransition {
    let Some(goal) = current else {
        return GoalTransition::Rejected(Rejection::NoGoal);
    };
    match goal.status {
        GoalStatus::Paused => {}
        GoalStatus::BudgetLimited if budget_allows_resume(goal) => {}
        GoalStatus::BudgetLimited => return GoalTransition::Rejected(Rejection::BudgetNotRaised),
        GoalStatus::Active | GoalStatus::Complete => {
            return GoalTransition::Rejected(Rejection::NotPaused);
        }
    }
    // 用户恢复目标时，两个连续计数清零（设计 5.3.1 节）。
    let mut resumed = with_status(goal, GoalStatus::Active);
    resumed.consecutive_completion_rejections = Some(0);
    resumed.consecutive_evaluation_failures = Some(0);
    resumed.pause_reason = None;
    GoalTransition::Applied(Some(resumed))
}

/// 预算触顶的目标现在能否继续：预算已被清除，或已提高到已用 token 以上。
fn budget_allows_resume(goal: &Goal) -> bool {
    goal.token_budget
        .is_none_or(|budget| budget > goal.tokens_used)
}

fn evaluation_passed(current: Option<&Goal>) -> GoalTransition {
    let Some(goal) = complete_goal(current) else {
        return GoalTransition::Rejected(rejection_for_not_complete(current));
    };
    // 评估通过：目标保持完成，两个连续计数清零（设计 5.3.1 节）。
    let mut passed = with_status(goal, GoalStatus::Complete);
    passed.consecutive_completion_rejections = Some(0);
    passed.consecutive_evaluation_failures = Some(0);
    GoalTransition::Applied(Some(passed))
}

fn evaluation_failed(current: Option<&Goal>) -> GoalTransition {
    let Some(goal) = complete_goal(current) else {
        return GoalTransition::Rejected(rejection_for_not_complete(current));
    };
    // 评估未通过：目标回到进行中，连续拒绝次数加一。评估得出了结论，连续评估失败清零。
    let mut failed = with_status(goal, GoalStatus::Active);
    failed.consecutive_completion_rejections =
        Some(goal.consecutive_completion_rejections.unwrap_or(0) + 1);
    failed.consecutive_evaluation_failures = Some(0);
    failed.pause_reason = None;
    GoalTransition::Applied(Some(failed))
}

fn request_pause(current: Option<&Goal>, reason: &str) -> GoalTransition {
    let Some(goal) = in_status(current, [GoalStatus::Active]) else {
        return GoalTransition::Rejected(not_in_status(current, [GoalStatus::Active]));
    };
    let reason = reason.trim();
    if reason.is_empty() {
        return GoalTransition::Rejected(Rejection::MissingPauseReason);
    }
    let mut paused = with_status(goal, GoalStatus::Paused);
    paused.pause_reason = Some(reason.to_owned());
    GoalTransition::Applied(Some(paused))
}

fn budget_reached(current: Option<&Goal>) -> GoalTransition {
    let Some(goal) = in_status(current, [GoalStatus::Active]) else {
        return GoalTransition::Rejected(not_in_status(current, [GoalStatus::Active]));
    };
    // 只有设了预算的目标才会因预算用完而停下；没有预算的目标不因用量停下。
    if goal.token_budget.is_none() {
        return GoalTransition::Rejected(Rejection::NoBudget);
    }
    GoalTransition::Applied(Some(with_status(goal, GoalStatus::BudgetLimited)))
}

fn clear(current: Option<&Goal>) -> GoalTransition {
    if current.is_none() {
        return GoalTransition::Rejected(Rejection::NoGoal);
    }
    GoalTransition::Applied(None)
}

/// 目标处于指定的状态之一时返回它。
fn in_status<const N: usize>(current: Option<&Goal>, statuses: [GoalStatus; N]) -> Option<&Goal> {
    current.filter(|goal| statuses.contains(&goal.status))
}

/// 已声明完成的目标。
fn complete_goal(current: Option<&Goal>) -> Option<&Goal> {
    in_status(current, [GoalStatus::Complete])
}

/// 评估结果所要求的起始状态不满足时的拒绝理由：没有目标，或目标没有声明完成。
fn rejection_for_not_complete(current: Option<&Goal>) -> Rejection {
    if current.is_none() {
        Rejection::NoGoal
    } else {
        Rejection::NotComplete
    }
}

/// 目标不在允许的起始状态里时，给出拒绝理由。
///
/// 没有目标是 [`Rejection::NoGoal`]。允许的起始状态里包含进行中时，按“不是进行中”拒绝，这是
/// 用户入口（暂停）对外的理由；否则允许的起始状态只有暂停，按“不是暂停”拒绝。
fn not_in_status<const N: usize>(current: Option<&Goal>, statuses: [GoalStatus; N]) -> Rejection {
    if current.is_none() {
        Rejection::NoGoal
    } else if statuses.contains(&GoalStatus::Active) {
        Rejection::NotActive
    } else {
        Rejection::NotPaused
    }
}

/// 要求目标处于进行中，把它改成指定状态。
fn from_active(current: Option<&Goal>, status: GoalStatus) -> GoalTransition {
    match in_status(current, [GoalStatus::Active]) {
        Some(goal) => GoalTransition::Applied(Some(with_status(goal, status))),
        None => GoalTransition::Rejected(not_in_status(current, [GoalStatus::Active])),
    }
}

/// 要求目标处于进行中或已声明完成，把它改成指定状态。
///
/// 四个操作的起始状态相同：评估判定阻塞和熔断（设计 5.3 节的状态表），以及用户中断和 Run 失败
/// 或停止。后两个对已声明完成的目标也成立：模型声明完成之后目标先处于 `complete`，等待评估；
/// 这时用户按了中断，或者这次 Run 没有正常结束，评估不会进行，目标不能留在 `complete`（那表示
/// 评估判定达成），转为暂停（设计 4.4.1 节、7.2.1 节）。
fn from_active_or_complete(current: Option<&Goal>, status: GoalStatus) -> GoalTransition {
    const FROM: [GoalStatus; 2] = [GoalStatus::Active, GoalStatus::Complete];
    match in_status(current, FROM) {
        Some(goal) => GoalTransition::Applied(Some(with_status(goal, status))),
        None => GoalTransition::Rejected(not_in_status(current, FROM)),
    }
}

/// 要求目标处于暂停状态，把它改成指定状态。
fn from_paused(current: Option<&Goal>, status: GoalStatus) -> GoalTransition {
    match in_status(current, [GoalStatus::Paused]) {
        Some(goal) => GoalTransition::Applied(Some(with_status(goal, status))),
        None => GoalTransition::Rejected(not_in_status(current, [GoalStatus::Paused])),
    }
}

/// 把目标改成指定状态，`revision` 加一，其余字段保持不变。
fn with_status(goal: &Goal, status: GoalStatus) -> Goal {
    let mut next = goal.clone();
    next.status = status;
    next.revision = goal.revision + 1;
    next
}
