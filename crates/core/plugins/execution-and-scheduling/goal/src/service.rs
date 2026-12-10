//! goal 的业务接口：校验、状态迁移、用量核算、写入会话元数据。
//!
//! `/goal` 命令、HTTP 接口和两个模型工具都调用这里的接口，所以几条入口的行为一致（设计 9.1 节）。
//! 本模块只负责目标的状态、用量与持久化：不提交输入，也不发布事件，这两件事随后续模块加入。
//!
//! 发布到服务总线上的名字是 `codeagent.execution.goal`（见 [`SERVICE_NAME`]）。业务接口本身不在
//! 服务总线上，由插件的装配方发布一个薄包装 [`GoalServiceHandle`]。
//!
//! # 内存里保留什么
//!
//! 目标只保存在会话元数据里：那是目标的唯一一份记录。业务接口在内存里只保留每个会话的辅助
//! 状态（设计 5.5.3 节），都不持久化，插件重新挂载后清空：
//!
//! - 本进程是否激活过这个目标，用于重启后的保护；
//! - 上一次写入元数据以来新增的用量：写入按阈值节流，没有写入的部分留在内存里；
//! - 已用时长计算到哪一刻，以及目标处于暂停的起始时刻；
//! - 连续空转的轮数；
//! - 当前这次 Run 已经按 Turn 累加的 token 数，Run 结算时用它校正用量。
//!
//! 读到的目标是元数据里的目标加上还没有写入的那部分用量：用量是核算后的值，状态和其余字段
//! 始终来自元数据。

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use agent_runtime_contracts::execution_and_scheduling::RunId;
use context_management_contracts::SessionId;
use context_management_contracts::session::service::SessionMetaService;

use crate::goal::accounting::{BudgetCheck, USAGE_WRITE_THRESHOLD, check_budget};
use crate::goal::clock::{self, Clock};
use crate::goal::state::{Goal, GoalAction, GoalStatus, GoalTransition, Rejection, transition};
use crate::goal::store::{GoalStore, PendingReplacement, StoreError, same_policy};
use crate::goal::wire::checkpoint_policy_from_objective;

/// goal 的业务接口发布到服务总线上时使用的服务名。
pub const SERVICE_NAME: &str = "codeagent.execution.goal";

/// 发布到服务总线上的 goal 业务接口。
///
/// [`GoalService`] 可以在测试里用假件构造；插件发布的是这个薄包装。使用方通过
/// `context.get::<GoalServiceHandle>()` 取得它，再调用其中的业务接口。
pub struct GoalServiceHandle(pub Arc<GoalService>);

impl std::ops::Deref for GoalServiceHandle {
    type Target = GoalService;

    fn deref(&self) -> &GoalService {
        &self.0
    }
}

impl cordis_plugin_sdk::Service for GoalServiceHandle {
    const NAME: &'static str = SERVICE_NAME;
}

/// goal 的业务接口。
pub struct GoalService {
    store: GoalStore,
    clock: Arc<dyn Clock>,
    /// 业务接口构造的时刻（毫秒）。一个会话第一次核算用时，时长从这里起算。
    started_at_ms: u64,
    /// 每个会话的进程内辅助状态。
    sessions: Mutex<HashMap<SessionId, SessionState>>,
}

/// 一个会话的进程内辅助状态。不持久化。
#[derive(Default)]
struct SessionState {
    /// 本进程是否激活过这个会话的目标。
    activated: bool,
    /// 上一次写入元数据以来新增的 token。
    unwritten_tokens: u64,
    /// 上一次写入元数据以来新增的已用时长（秒）。它与 token 走同一个写入节流。
    unwritten_seconds: u64,
    /// 已用时长已经计算到的时刻（毫秒）。为空表示这个会话还没有核算过。
    accounted_at_ms: Option<u64>,
    /// 当前这次暂停的开始时刻（毫秒）。目标不在暂停中时为空。
    paused_since_ms: Option<u64>,
    /// 已经结束的暂停的总时长（毫秒），在下一次核算时从经过的时间里扣除。
    paused_ms: u64,
    /// 连续空转的轮数。
    idle_rounds: u32,
    /// 当前这次 Run 的标识，以及它已经按 Turn 累加的 token 数。
    run: Option<(RunId, u64)>,
}

impl SessionState {
    /// 自上一次核算以来、目标处于进行中的秒数，然后把计算起点推进到现在。
    ///
    /// 一个会话第一次核算时，时长从业务接口构造的时刻起算。
    fn take_billable_seconds(&mut self, now_ms: u64, started_at_ms: u64) -> u64 {
        let since = self.accounted_at_ms.unwrap_or(started_at_ms);
        let elapsed_ms = now_ms.saturating_sub(since);
        // 扣除其中目标处于暂停的时间：已经结束的暂停，加上此刻正在进行的这一段。
        let mut paused_ms = self.paused_ms;
        if let Some(paused_since) = self.paused_since_ms {
            paused_ms = paused_ms.saturating_add(now_ms.saturating_sub(paused_since));
        }
        self.accounted_at_ms = Some(now_ms);
        self.paused_ms = 0;
        elapsed_ms.saturating_sub(paused_ms) / 1_000
    }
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
        let clock = clock::system_clock();
        let started_at_ms = clock.now_ms();
        Self {
            store: GoalStore::new(meta),
            clock,
            started_at_ms,
            sessions: Mutex::new(HashMap::new()),
        }
    }

    /// 换一个时钟。测试用它注入可以推进的假时钟。
    pub fn with_clock(mut self, clock: Arc<dyn Clock>) -> Self {
        self.started_at_ms = clock.now_ms();
        self.clock = clock;
        self
    }

    /// 当前时间（毫秒）。
    fn now_ms(&self) -> u64 {
        self.clock.now_ms()
    }

    /// 取这个会话的进程内状态，在锁内读取或修改。
    fn with_state<R>(&self, session: &SessionId, read: impl FnOnce(&mut SessionState) -> R) -> R {
        let mut sessions = self
            .sessions
            .lock()
            .expect("the goal service state lock is not poisoned");
        read(sessions.entry(session.clone()).or_default())
    }

    /// 读取会话的当前目标；没有目标时返回 `None`。
    ///
    /// 已用 token 和已用时长是核算后的值：元数据里的数，加上还没有写入的那部分。
    pub async fn get(&self, session: &SessionId) -> Result<Option<Goal>, GoalError> {
        let mut goal = self.load(session).await?;
        if let Some(goal) = goal.as_mut() {
            self.add_unwritten(session, goal);
        }
        Ok(goal)
    }

    /// 从元数据读出目标，并带上只在进程内保留的连续空转轮数。
    ///
    /// 这里不加上还没有写入的用量：要写入目标的调用方必须以元数据里的值为准，否则会把这部分
    /// 用量写两次。
    async fn load(&self, session: &SessionId) -> Result<Option<Goal>, GoalError> {
        let mut goal = self.store.load(session).await?;
        if let Some(goal) = goal.as_mut() {
            goal.idle_rounds = self.with_state(session, |state| state.idle_rounds);
        }
        Ok(goal)
    }

    /// 把还没有写入的用量加到读出的目标上。
    fn add_unwritten(&self, session: &SessionId, goal: &mut Goal) {
        let (tokens, seconds) = self.with_state(session, |state| {
            (state.unwritten_tokens, state.unwritten_seconds)
        });
        goal.tokens_used = goal.tokens_used.saturating_add(tokens);
        goal.time_used_seconds = goal.time_used_seconds.saturating_add(seconds);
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
        let current = self.load(session).await?;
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
        let Some(current) = self.load(session).await? else {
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

    /// 对目标执行一个只改状态的操作，然后写入。
    ///
    /// 续推监听器用它写入续推判断的结果；后续的评估也用它。操作被拒绝时返回
    /// [`GoalError::Rejected`]，不写入。写入后目标带上了还没有写入的用量。
    ///
    /// 本方法只接收不带评估理由和时间的操作。评估次数和两个连续评估计数的更新由评估的辅助
    /// 函数负责，不在这里进行。
    pub async fn apply(
        &self,
        session: &SessionId,
        action: GoalAction,
    ) -> Result<Option<Goal>, GoalError> {
        let current = self.load(session).await?;
        let mut next = match transition(current.as_ref(), action) {
            GoalTransition::Applied(next) => next,
            GoalTransition::Rejected(reason) => return Err(GoalError::Rejected(reason)),
        };
        match next.as_mut() {
            Some(goal) => self.save(session, goal).await?,
            None => self.store.clear(session).await?,
        }
        self.note_status_change(session, next.as_ref());
        Ok(next)
    }

    /// 暂停或恢复目标。这两个操作都不会删除目标。
    async fn change_status(
        &self,
        session: &SessionId,
        action: GoalAction,
    ) -> Result<Goal, GoalError> {
        match self.apply(session, action).await? {
            Some(goal) => Ok(goal),
            None => unreachable!("pausing or resuming never deletes the goal"),
        }
    }

    /// 删除目标与待替换记录，并清掉这个会话的进程内状态。
    ///
    /// 会话里没有目标时同样成功，并且不写入也不删除任何内容（设计 9.3.1 节：`clear` 在没有目标
    /// 时返回空）。有目标时删除目标，连同它的待替换记录。
    pub async fn clear(&self, session: &SessionId) -> Result<(), GoalError> {
        if self.store.load(session).await?.is_none() {
            return Ok(());
        }
        self.store.clear(session).await?;
        self.sessions
            .lock()
            .expect("the goal service state lock is not poisoned")
            .remove(session);
        Ok(())
    }

    /// 把一段用量累加到目标上，返回核算后的目标；没有目标时返回 `None`。
    ///
    /// 每个 Turn 结束后由监听器调用一次，Run 结算时也用它校正用量。
    ///
    /// `run` 是这段用量所属的 Run。属于同一次 Run 的用量同时记到“这次 Run 已经按 Turn 累加的
    /// token 数”上（见 [`GoalService::run_tokens`]）；`None` 表示调用方不声明它属于哪次 Run。
    ///
    /// 写入规则（设计 5.5.2 节、6.6 节）：
    ///
    /// - 核算值是元数据里的已用量，加上内存里还没有写入的新增量，再加上这一段的用量。
    /// - 新增量达到 [`USAGE_WRITE_THRESHOLD`] 个 token 时写入一次元数据，写入后新增量清零；
    ///   否则不写入，只更新内存里的新增量。时长与 token 走同一个节流。
    /// - 核算后预算触顶时，不论新增量多少都立即写入，目标转为 `budget_limited`。
    ///
    /// 用量总是累加的，即使目标不处于进行中：这些 token 是为这个目标用掉的。预算触顶的状态
    /// 转换只对进行中的目标成立。
    ///
    /// 返回的目标是这次调用的结果，不缓存在服务里。
    pub async fn add_usage(
        &self,
        session: &SessionId,
        tokens: u64,
        elapsed_seconds: u64,
        run: Option<&RunId>,
    ) -> Result<Option<Goal>, GoalError> {
        let Some(mut goal) = self.load(session).await? else {
            // 没有目标：这段用量不属于任何目标，不记。
            self.with_state(session, |state| state.run = None);
            return Ok(None);
        };
        let unwritten = self.with_state(session, |state| {
            state.unwritten_tokens = state.unwritten_tokens.saturating_add(tokens);
            state.unwritten_seconds = state.unwritten_seconds.saturating_add(elapsed_seconds);
            match run {
                // 换了一次 Run：上一次 Run 留下的记录不能算到这一次上，从头累加。
                Some(run)
                    if state
                        .run
                        .as_ref()
                        .is_none_or(|(recorded, _)| recorded != run) =>
                {
                    state.run = Some((run.clone(), tokens));
                }
                // 同一次 Run 的又一段用量。
                Some(_) => {
                    if let Some((_, counted)) = state.run.as_mut() {
                        *counted = counted.saturating_add(tokens);
                    }
                }
                // 调用方不声明它属于哪次 Run：不动这次 Run 的记录。
                None => {}
            }
            state.unwritten_tokens
        });
        self.add_unwritten(session, &mut goal);
        // 预算触顶：目标转为 budget_limited，并且立即写入。
        let budget_reached = goal.status == GoalStatus::Active
            && check_budget(goal.tokens_used, goal.token_budget) == BudgetCheck::Reached;
        if budget_reached {
            goal = match transition(Some(&goal), GoalAction::BudgetReached) {
                GoalTransition::Applied(Some(next)) => next,
                // 进行中、设有预算、预算已触顶：这个操作不会被拒绝。
                _ => unreachable!("an active goal with a reached budget becomes budget_limited"),
            };
        }
        if budget_reached || unwritten >= USAGE_WRITE_THRESHOLD {
            // 写入的是元数据里的目标，`save` 会带上还没有写入的用量。每次写入让版本号加一：
            // 预算触顶时新的版本号和状态来自状态迁移，否则只把版本号加一。
            let mut to_save = self.load(session).await?;
            if let Some(to_save) = to_save.as_mut() {
                to_save.status = goal.status;
                to_save.revision = goal.revision;
                if !budget_reached {
                    to_save.revision += 1;
                }
                self.save(session, to_save).await?;
                // 返回的目标与写入的一致。
                goal.revision = to_save.revision;
                goal.updated_at = to_save.updated_at;
            }
        }
        Ok(Some(goal))
    }

    /// 自上一次核算以来，目标处于进行中的秒数。
    ///
    /// 监听器在每个 Turn 结束后调用它，把结果连同这一轮的 token 数交给 [`GoalService::add_usage`]。
    /// 目标处于暂停的时间不计入（设计 Q-15）。
    pub(crate) fn take_billable_seconds(&self, session: &SessionId) -> u64 {
        let now = self.now_ms();
        self.with_state(session, |state| {
            state.take_billable_seconds(now, self.started_at_ms)
        })
    }

    /// 这次 Run 已经按 Turn 累加的 token 数。
    ///
    /// 只在记录属于这次 Run 时有效。询问不一定每次 Run 都会发布（例如用户在 Run 执行期间提交了
    /// 新的输入），上一次 Run 留下的记录不能算到这一次上。
    pub(crate) fn run_tokens(&self, session: &SessionId, run: &RunId) -> u64 {
        self.with_state(session, |state| match &state.run {
            Some((recorded, tokens)) if recorded == run => *tokens,
            _ => 0,
        })
    }

    /// 一次续推询问处理完毕：这次 Run 的用量已经结算，去掉它的记录。
    ///
    /// 只在记录属于这次 Run 时清除。
    pub(crate) fn note_run_ended(&self, session: &SessionId, run: &RunId) {
        self.with_state(session, |state| {
            if state
                .run
                .as_ref()
                .is_some_and(|(recorded, _)| recorded == run)
            {
                state.run = None;
            }
        });
    }

    /// 记录暂停的时刻，用来从已用时长里扣除目标处于暂停的时间（设计 Q-15）。
    ///
    /// 目标转为暂停的各条路径都经过 [`GoalService::apply`]，由它调用；不需要单独调用。
    fn note_pause(&self, session: &SessionId) {
        let now = self.now_ms();
        self.with_state(session, |state| {
            // 已经在暂停中时不重复记录：这次暂停从它开始的那一刻算起。
            if state.paused_since_ms.is_none() {
                state.paused_since_ms = Some(now);
            }
        });
    }

    /// 记录恢复的时刻：这次暂停的时长从已用时长里扣除。
    fn note_resume(&self, session: &SessionId) {
        let now = self.now_ms();
        self.with_state(session, |state| {
            if let Some(since) = state.paused_since_ms.take() {
                state.paused_ms = state.paused_ms.saturating_add(now.saturating_sub(since));
            }
        });
    }

    /// 目标写入之后，按它新的状态记录暂停或恢复的时刻。
    fn note_status_change(&self, session: &SessionId, goal: Option<&Goal>) {
        match goal.map(|goal| goal.status) {
            Some(GoalStatus::Paused) => self.note_pause(session),
            Some(GoalStatus::Active | GoalStatus::Complete | GoalStatus::BudgetLimited) => {
                self.note_resume(session)
            }
            // 目标被删除：没有可以计时的对象。
            None => self.with_state(session, |state| {
                state.paused_since_ms = None;
                state.paused_ms = 0;
            }),
        }
    }

    /// 记下“本进程激活过这个会话的目标”。
    ///
    /// `/goal` 命令和 HTTP 接口在提交第一条输入之前调用（设计 5.6.2 节）。
    pub fn mark_activated(&self, session: &SessionId) {
        self.with_state(session, |state| state.activated = true);
    }

    /// 本进程是否激活过这个会话的目标。
    pub fn is_activated(&self, session: &SessionId) -> bool {
        self.with_state(session, |state| state.activated)
    }

    /// 读出目标，对它做一个改动，然后写入并重读确认。
    ///
    /// 目标的版本号不等于 `expected_revision` 时，说明它已经不是调用方据以计算的那个版本：这
    /// 期间有别的写入方改过目标。此时返回 [`Rejection::Stale`]，不写入。
    ///
    /// 连续空转的轮数（`idle_rounds`）只在进程内保留，不随目标写入元数据：`edit` 对它的改动
    /// 记在内存里，版本号照样加一。
    ///
    /// 每次写入让 `revision` 加一。返回写入后的目标。
    pub async fn revise(
        &self,
        session: &SessionId,
        expected_revision: u64,
        edit: impl FnOnce(&mut Goal),
    ) -> Result<Goal, GoalError> {
        let mut goal = self
            .load(session)
            .await?
            .ok_or(GoalError::Rejected(Rejection::NoGoal))?;
        if goal.revision != expected_revision {
            return Err(GoalError::Rejected(Rejection::Stale));
        }
        goal.revision += 1;
        edit(&mut goal);
        let idle_rounds = goal.idle_rounds;
        self.with_state(session, |state| state.idle_rounds = idle_rounds);
        self.save(session, &mut goal).await?;
        Ok(goal)
    }

    /// 清空全部进程内状态。插件代次退出时调用（设计 10.5.2 节）。
    pub fn clear_in_memory_state(&self) {
        self.sessions
            .lock()
            .expect("the goal service state lock is not poisoned")
            .clear();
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
        self.note_status_change(session, Some(&next));
        Ok(next)
    }

    /// 写入目标：先带上还没有写入的用量，填上更新时间，写入并重读确认。
    ///
    /// 任何一次写入都带上这部分用量。元数据里的目标被整体替换，不带上的话这部分用量就丢了。
    /// 写入成功后内存里的新增量清零；写入失败时保持不变，留给下一次写入。
    async fn save(&self, session: &SessionId, goal: &mut Goal) -> Result<(), GoalError> {
        self.add_unwritten(session, goal);
        goal.updated_at = self.now_ms();
        self.store.save(session, goal).await?;
        self.with_state(session, |state| {
            state.unwritten_tokens = 0;
            state.unwritten_seconds = 0;
        });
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
