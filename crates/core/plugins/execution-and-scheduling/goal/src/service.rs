//! goal 的业务接口：校验、状态迁移、写入会话元数据。
//!
//! `/goal` 命令、HTTP 接口和两个模型工具都调用这里的接口，所以几条入口的行为一致（设计 9.1 节）。
//! 本模块只负责目标的状态与持久化：不提交输入，也不发布事件，这两件事随后续模块加入。
//!
//! 发布到服务总线上的名字是 `codeagent.execution.goal`（见 [`SERVICE_NAME`]），由插件的装配方
//! 发布。

use std::sync::Arc;

use context_management_contracts::SessionId;
use context_management_contracts::session::service::SessionMetaService;

use crate::goal::clock::{self, Clock};
use crate::goal::state::{Goal, GoalAction, GoalStatus, GoalTransition, Rejection, transition};
use crate::goal::store::{GoalStore, PendingReplacement, StoreError, same_policy};
use crate::goal::wire::checkpoint_policy_from_objective;

/// goal 的业务接口发布到服务总线上时使用的服务名。
pub const SERVICE_NAME: &str = "codeagent.execution.goal";

/// goal 的业务接口。
pub struct GoalService {
    store: GoalStore,
    clock: Arc<dyn Clock>,
}

/// 一次“提交目标”的结果。
#[derive(Clone, Debug, PartialEq)]
pub enum SetOutcome {
    /// 会话里没有目标，或者上一个目标已完成：创建了一个新目标。
    Created(Goal),
    /// 提交的目标文本与现有目标相同：更新了现有目标，没有新建。
    Updated(Goal),
    /// 用户确认了替换：旧目标被新目标替换。
    Replaced(Goal),
    /// 现有目标未完成，而提交的目标文本不同：已记下待替换的请求，等待用户确认。
    NeedsConfirmation {
        /// 当前的目标，没有被改动。
        current: Goal,
        /// 记下的替换内容。
        pending: PendingReplacement,
    },
}

/// 业务接口返回的错误。
#[derive(Clone, Debug, PartialEq)]
pub enum GoalError {
    /// 读写会话元数据失败。
    Store(StoreError),
    /// 操作对当前状态不成立，目标不变。
    Rejected(Rejection),
    /// 用户确认替换，但会话里没有待替换记录。
    NoPendingReplacement,
    /// 用户确认替换，但待替换记录与当前目标或确认的内容不一致。
    PendingMismatch,
}

impl From<StoreError> for GoalError {
    fn from(error: StoreError) -> Self {
        GoalError::Store(error)
    }
}

impl GoalService {
    /// 用会话元数据服务构造，时钟取系统时钟。
    pub fn new(meta: Arc<SessionMetaService>) -> Self {
        Self {
            store: GoalStore::new(meta),
            clock: clock::system_clock(),
        }
    }

    /// 换一个时钟。测试用它注入可以推进的假时钟。
    pub fn with_clock(mut self, clock: Arc<dyn Clock>) -> Self {
        self.clock = clock;
        self
    }

    /// 当前时间（毫秒）。
    fn now_ms(&self) -> u64 {
        self.clock.now_ms()
    }

    /// 读取会话的当前目标；没有目标时返回 `None`。
    pub async fn get(&self, session: &SessionId) -> Result<Option<Goal>, GoalError> {
        Ok(self.store.load(session).await?)
    }

    /// 提交一个目标：创建、更新、请求确认替换，或按确认执行替换。
    ///
    /// 判断顺序见设计 5.7.2 节：
    ///
    /// 1. `confirmed` 为真：核对待替换记录存在，并且它与当前目标、提交的内容一致，然后替换。
    ///    不一致时返回错误，不改动任何内容。
    /// 2. 没有目标，或者现有目标已完成：创建新目标。
    /// 3. 提交的目标文本与现有目标相同：更新现有目标的预算与状态，计数清零。
    /// 4. 其余情况：记下待替换的请求，返回 [`SetOutcome::NeedsConfirmation`]。
    pub async fn set(
        &self,
        session: &SessionId,
        objective: &str,
        token_budget: Option<u64>,
        confirmed: bool,
    ) -> Result<SetOutcome, GoalError> {
        let current = self.store.load(session).await?;
        if confirmed {
            let goal = self
                .replace(session, current.as_ref(), objective, token_budget)
                .await?;
            return Ok(SetOutcome::Replaced(goal));
        }
        if current
            .as_ref()
            .is_none_or(|goal| goal.status == GoalStatus::Complete)
        {
            let goal = self
                .create(session, current.as_ref(), objective, token_budget)
                .await?;
            return Ok(SetOutcome::Created(goal));
        }
        let Some(current) = current else {
            unreachable!("an unfinished goal exists at this point")
        };
        if current.objective == objective {
            let goal = self.update(session, &current, token_budget).await?;
            return Ok(SetOutcome::Updated(goal));
        }
        let pending = PendingReplacement {
            existing_goal_id: current.goal_id.clone(),
            objective: objective.to_owned(),
            token_budget,
            checkpoint_policy: checkpoint_policy_from_objective(objective),
        };
        self.store.save_pending(session, &pending).await?;
        Ok(SetOutcome::NeedsConfirmation { current, pending })
    }

    /// 设置或清除预算。
    ///
    /// 目标处于 `budget_limited` 时，新预算（或清除预算）让它可以继续，目标回到进行中；新预算
    /// 仍然不高于已用 token 时返回 [`Rejection::BudgetNotRaised`]，不写入。目标处于其他状态时
    /// 只改预算，状态不变。
    pub async fn set_budget(
        &self,
        session: &SessionId,
        token_budget: Option<u64>,
    ) -> Result<Option<Goal>, GoalError> {
        let Some(current) = self.store.load(session).await? else {
            return Err(GoalError::Rejected(Rejection::NoGoal));
        };
        // 预算触顶的目标：先把新的预算写进内存里的目标，再对它调用恢复。恢复成功时它已经带上了
        // 新的 `revision`；恢复被拒绝说明新预算仍然不高于已用 token。
        let mut next = if current.status == GoalStatus::BudgetLimited {
            resumed(&with_budget(&current, token_budget))?
        } else {
            // 其他状态的目标只改预算：`revision` 加一，其余不变。
            with_new_revision(with_budget(&current, token_budget))
        };
        self.save(session, &mut next).await?;
        Ok(Some(next))
    }

    /// 暂停目标。只有进行中的目标可以暂停。
    pub async fn pause(&self, session: &SessionId) -> Result<Goal, GoalError> {
        self.change_status(session, GoalAction::Pause).await
    }

    /// 恢复目标。暂停的目标可以恢复；预算触顶的目标要在预算提高或清除之后才能恢复。
    pub async fn resume(&self, session: &SessionId) -> Result<Goal, GoalError> {
        self.change_status(session, GoalAction::Resume).await
    }

    /// 删除目标与待替换记录。没有目标时返回 [`Rejection::NoGoal`]。
    pub async fn clear(&self, session: &SessionId) -> Result<(), GoalError> {
        let current = self.store.load(session).await?;
        match transition(current.as_ref(), GoalAction::Clear) {
            // 清除的结果只会是“目标被删除”。
            GoalTransition::Applied(_) => {}
            GoalTransition::Rejected(reason) => return Err(GoalError::Rejected(reason)),
        }
        self.store.clear(session).await?;
        Ok(())
    }

    /// 读取目标，对它执行一个只改状态的操作（暂停、恢复），然后写入。
    async fn change_status(
        &self,
        session: &SessionId,
        action: GoalAction,
    ) -> Result<Goal, GoalError> {
        let current = self.store.load(session).await?;
        let mut next = match transition(current.as_ref(), action) {
            // 暂停和恢复都不会删除目标。
            GoalTransition::Applied(Some(next)) => next,
            GoalTransition::Applied(None) => unreachable!("a status change never deletes the goal"),
            GoalTransition::Rejected(reason) => return Err(GoalError::Rejected(reason)),
        };
        self.save(session, &mut next).await?;
        Ok(next)
    }

    /// 创建一个新目标并写入。上一个目标已完成时，它留下的待替换记录一并清除。
    async fn create(
        &self,
        session: &SessionId,
        current: Option<&Goal>,
        objective: &str,
        token_budget: Option<u64>,
    ) -> Result<Goal, GoalError> {
        let mut goal = fresh(transition(
            current,
            GoalAction::Create {
                objective: objective.to_owned(),
                token_budget,
                checkpoint_policy: checkpoint_policy_from_objective(objective),
            },
        ))?;
        goal.thread_id = session.as_str().to_owned();
        let created_at = self.now_ms();
        goal.created_at = created_at;
        goal.updated_at = created_at;
        // 先清掉上一个目标留下的待替换记录，再写入新的目标：新的目标不属于任何待替换的请求，
        // 那条记录不能再被确认。清理失败时目标还没有写入，会话里什么都没有变。
        if self.store.load_pending(session).await?.is_some() {
            self.store.clear_pending(session).await?;
        }
        self.store.save(session, &goal).await?;
        Ok(goal)
    }

    /// 按用户的确认替换目标，并清除待替换记录。
    async fn replace(
        &self,
        session: &SessionId,
        current: Option<&Goal>,
        objective: &str,
        token_budget: Option<u64>,
    ) -> Result<Goal, GoalError> {
        let Some(pending) = self.store.load_pending(session).await? else {
            return Err(GoalError::NoPendingReplacement);
        };
        let checkpoint_policy = checkpoint_policy_from_objective(objective);
        let replaces_current_goal =
            current.is_some_and(|goal| goal.goal_id == pending.existing_goal_id);
        let same_request = pending.objective == objective
            && pending.token_budget == token_budget
            && same_policy(
                pending.checkpoint_policy.as_ref(),
                checkpoint_policy.as_ref(),
            );
        if !(replaces_current_goal && same_request) {
            return Err(GoalError::PendingMismatch);
        }
        let mut goal = fresh(transition(
            current,
            GoalAction::Replace {
                objective: objective.to_owned(),
                token_budget,
                checkpoint_policy,
            },
        ))?;
        let created_at = self.now_ms();
        goal.created_at = created_at;
        goal.updated_at = created_at;
        // 待替换记录只用于这一次确认：无论接下来写入目标是否成功，它都不能再被用一次。
        // 写入失败时旧目标保持不变，用户重新提交替换请求即可。
        self.store.clear_pending(session).await?;
        self.store.save(session, &goal).await?;
        Ok(goal)
    }

    /// 目标文本相同时更新现有目标：改预算，两个连续计数清零，并让目标继续进行。
    ///
    /// 让目标继续进行的做法与 [`GoalService::resume`] 相同：暂停的目标回到进行中；预算触顶的
    /// 目标在新预算允许时回到进行中，仍然触顶时保持 `budget_limited`。后一种情况不算错误：
    /// 预算的修改是有效的，照常保存，两个连续计数照样清零。
    async fn update(
        &self,
        session: &SessionId,
        current: &Goal,
        token_budget: Option<u64>,
    ) -> Result<Goal, GoalError> {
        let staged = with_budget(current, token_budget);
        let mut next = match current.status {
            // 恢复自己把 `revision` 加一，并且清零两个连续计数。
            GoalStatus::Paused => resumed(&staged)?,
            GoalStatus::BudgetLimited => resumed(&staged).unwrap_or_else(|error| match error {
                GoalError::Rejected(Rejection::BudgetNotRaised) => restarted(&staged),
                other => {
                    unreachable!("only an unraised budget stops a budget-limited goal: {other:?}")
                }
            }),
            GoalStatus::Active | GoalStatus::Complete => restarted(&staged),
        };
        self.save(session, &mut next).await?;
        Ok(next)
    }

    /// 填上更新时间后写入目标。写入成功时目标带上了更新时间，调用方继续使用同一个对象。
    async fn save(&self, session: &SessionId, goal: &mut Goal) -> Result<(), GoalError> {
        goal.updated_at = self.now_ms();
        self.store.save(session, goal).await?;
        Ok(())
    }
}

/// 创建或替换的结果是一个新目标；被拒绝时返回拒绝理由。
fn fresh(result: GoalTransition) -> Result<Goal, GoalError> {
    match result {
        GoalTransition::Applied(Some(goal)) => Ok(goal),
        // 创建和替换只会得到一个新目标，不会删除目标。
        GoalTransition::Applied(None) => unreachable!("creating or replacing yields a goal"),
        GoalTransition::Rejected(reason) => Err(GoalError::Rejected(reason)),
    }
}

/// 把新的预算写进目标，其余字段不变。`revision` 不在这里加一：随后的恢复会加，没有恢复时由
/// [`with_new_revision`] 或 [`restarted`] 加。
fn with_budget(goal: &Goal, token_budget: Option<u64>) -> Goal {
    let mut next = goal.clone();
    next.token_budget = token_budget;
    next
}

/// 把目标的 `revision` 加一，其余字段不变。
fn with_new_revision(mut goal: Goal) -> Goal {
    goal.revision += 1;
    goal
}

/// 把目标的 `revision` 加一并清零两个连续计数，状态与其余字段不变。
///
/// 用户重新提交同一个目标时使用：连续的拒绝和评估失败从这一次重新计数。
fn restarted(goal: &Goal) -> Goal {
    let mut next = with_new_revision(goal.clone());
    next.consecutive_completion_rejections = Some(0);
    next.consecutive_evaluation_failures = Some(0);
    next.pause_reason = None;
    next
}

/// 对已经改过预算的目标执行恢复。
fn resumed(goal: &Goal) -> Result<Goal, GoalError> {
    match transition(Some(goal), GoalAction::Resume) {
        GoalTransition::Applied(Some(next)) => Ok(next),
        GoalTransition::Applied(None) => unreachable!("resuming never deletes the goal"),
        GoalTransition::Rejected(reason) => Err(GoalError::Rejected(reason)),
    }
}
