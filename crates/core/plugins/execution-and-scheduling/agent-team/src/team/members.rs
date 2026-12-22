//! 成员台账：成员会话上的一次后台轮次 = 一次 `run_agent` + 一次 `wait_submission`。
//!
//! 台账只做两件事：**登记**已经受理的轮次，并在轮次收场（或被取消）时把监控任务收回来。它不建
//! 会话、不提交输入、不写档案——那些是生命周期层（[`super::lifecycle`]）的职责。
//!
//! # 所有权：台账拥有 future，协调器不拥有
//!
//! [`MemberLedger::spawn`] 接收的是**已经构造好的**结算 future（[`SettleFuture`]），而不是一个
//! "告诉它去哪儿结算"的回调：生命周期层把"等终态 → 写档案 → 写汇报 → 唤醒 leader"整段编成
//! 一个 future 交给台账，此后这段逻辑的所有权与生命周期都归台账。协调器（以及装配）不保存、
//! 不轮询、也不单独取消这个 future——它们只能通过 [`MemberLedger::cancel_all`] /
//! [`MemberLedger::drain`] 请求台账结束它。这样"谁在后台推进轮次"有唯一答案：台账关掉，轮次
//! 就没了。
//!
//! 由此有一条推论：结算 future **只在它自己跑完时算完成**。台账取消时 future 被**丢弃**，不会
//! 跑完。注意这条保证不是"提交/回滚"级别的：取消可能正好落在结算已经做了一半的窗口里（例如档案
//! 已经置 `idle`、汇报还没写），此时会留下**部分结算**。模块只承诺"取消之后不会再有新的推进"，
//! 不承诺"取消之后磁盘上什么都没有"；把部分结算收敛成它真实的归宿是终止与代次收尾路径的职责。
//!
//! # 三层取消信号
//!
//! 台账持有三类信号，语义分开：
//!
//! - `generation`（构造时传入）：**代次**信号，台账只观察、不取消。装配在代次退出时先
//!   `cancel` 再 drain，因此在途轮次自己就会收场，台账不必去改这一代的东西。
//! - `rounds`（台账自持）：**台账级**轮次信号，只有 [`MemberLedger::cancel_all`]（以及 `drain`
//!   的第一步）取消它。取消它是"结束所有在途轮次"。
//! - 每一轮自持的**成员级**令牌：一个独立、**没有子令牌**的 [`CancellationToken`]，在 `spawn`
//!   时创建并按 `(团队, 成员)` 归档。只有 [`MemberLedger::cancel_member`] 取消它，因此终止一个
//!   成员只结束它自己的轮次，其他成员的轮次照常推进。
//!
//! `generation` 与 `rounds` 分开的理由：`drain` 必须能结束在途轮次，否则一个挂起的
//! `wait_submission` 会让 join 永远等下去；但 `drain` 只是"结束这些轮次"，不该顺手把代次信号也
//! 取消掉——那会让同一代里其他层（档案、邮箱、存活巡检）的下一次操作提前失效。
//! [`CancellationToken`] 没有父子令牌，因此这里用"监控任务同时观察多个令牌"的等价做法，而不是
//! 给某个令牌挂子令牌。
//!
//! 成员级令牌在监控任务结束时由 `RoundGuard` 摘除（与计数同一个守卫），因此台账不会随成员轮次
//! 无限长下去；`cancel_member` 只数**本次真正取消**的令牌（已经取消的令牌不重复计数），第二次调用
//! 返回 0。
//!
//! # 计数与任务集合
//!
//! 每个 `(团队, 成员)` 一个活跃计数：`spawn` 在**提交时**加一，监控任务结束时（正常完成、被
//! 取消、甚至恐慌展开）减一，计数归零即删键。计数在 `spawn` 返回前就已加好，因此
//! [`MemberLedger::running_rounds`] 在 `spawn` 之后立刻读到 1，不会因为任务还没被调度而读到 0。
//!
//! 已结束的监控任务由 [`MemberLedger::spawn`] 顺手回收（`JoinSet::try_join_next`）：台账活到
//! 代次结束，不回收就会随成员轮次一直长。
//!
//! # 关闭
//!
//! [`MemberLedger::drain`] 是唯一的关闭点：先置 `closed`、再取消轮次、最后 join 全部任务；之后
//! [`MemberLedger::spawn`] 一律返回 [`AgentTeamError::Internal`]（`detail` 固定为
//! `the member ledger is closed`）。`drain` 幂等——第二次调用时任务集合已空，直接返回。
//!
//! # 取消后档案里留下什么状态
//!
//! 台账自己**不写**档案：被取消的轮次要么没有开始结算（档案保持原值，通常是 `running`，因为
//! 协调器在派生时就是这样写的），要么停在部分结算上（见上一节）。台账不补写一个假的 `idle`：
//! 这一轮并没有结束，谎报空闲只会让 leader 以为成员还可以接活。把这一行收敛成它真实的归宿
//! （移除名册或标记关闭）是代次退出与成员终止路径的职责，不属于台账。
//!
//! # 取消时任务登记簿的收场
//!
//! 代次退出与台账 `drain` 取消的是监控任务，结算 future 被丢弃；如果不再处理，已经登记的任务会
//! 永远停在 `Running`。因此这两条取消分支在丢弃结算 future 之前按 [`CancelOrigin::Shutdown`]
//! 请求一次 [`TaskRuntimePort::stop`]：任务运行时可能已经随代次退役，失败只记 WARN，不让 `drain`
//! 失败。**成员级取消（`cancel_member`，成员终止）不在这里 stop**：终止链路的
//! `ShutdownCoordinator::converge` 会按名册编号请求 `CancelOrigin::Parent`，台账不重复请求。

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use agent_team_contracts::AgentTeamError;
use core_contracts::{CancellationToken, SessionId};
use subagent_contracts::BoxFuture;
use subagent_contracts::ports::{CancelOrigin, TaskId, TaskRuntimePort};
use tokio::task::JoinSet;

use chrono::{DateTime, Utc};

use super::lock;

/// 台账关闭后 [`MemberLedger::spawn`] 的固定说明。
const LEDGER_CLOSED: &str = "the member ledger is closed";

/// 一次后台轮次：成员会话上的一次 `run_agent` + `wait_submission`。
///
/// 台账只按它记账与取消：`session_id` 指出"哪一轮"，`submission_id` 指出"等哪一个终态"，
/// `(team_name, member_name)` 是计数与诊断的键。它不持有结算逻辑，结算逻辑在
/// [`SettleFuture`] 里；任务登记簿里的轮次编号随记录带下去，结算 future 据此把这一轮结算成终态。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MemberRound {
    /// 轮次所属的团队名。
    pub team_name: String,
    /// 轮次所属的成员名（团队内唯一）。
    pub member_name: String,
    /// 成员会话标识；等于成员的代理标识。
    pub session_id: SessionId,
    /// 本次轮次在运行时那边的提交标识，`wait_submission` 按它等终态。
    pub submission_id: String,
    /// 这一轮在任务登记簿里的编号；任务运行时不可用时为 `None`（本轮不登记任务）。
    ///
    /// 每次受理一轮就登记一次，因此它是**本轮**的编号（不是成员终身一个编号）。结算 future 用它
    /// 把任务结算成终态；终止路径按名册里的 `Member.task_id` 请求 `stop`。
    pub task_id: Option<TaskId>,
    /// 这一轮开始的时间；任务历史按它记录起止。
    pub started_at: DateTime<Utc>,
}

/// 监控任务结束时调用的回调：成功 settle 或被取消。
///
/// 生命周期层负责把"等终态、写档案、写汇报、唤醒 leader"编进这个 future；台账只负责让它跑完或
/// 丢弃它。见模块文档的"所有权"一节。
///
/// 类型直接取契约 crate 的对象安全 future 别名（与各层端口同一个形状），本 crate 因此不需要为了
/// 一个别名引入生产依赖。
pub type SettleFuture = BoxFuture<'static, ()>;

/// 成员轮次台账：持有监控任务，代次退出时可取消并 join。
///
/// 台账是**轮次 future 的唯一所有者**（见模块文档）：登记之后，轮次由这里的监控任务推进，调用
/// 方拿到的只是受理结果。因此它需要独占所有权来 `spawn`（`&mut self`），而诊断查询与取消只需要
/// `&self`。
///
/// 不实现 `Clone`：台账是唯一所有者的句柄，复制一份会让"谁来 drain"变得含糊。需要共享时由装配
/// 用 `Arc<Mutex<MemberLedger>>` 包一层（生命周期层就是这样做的）。
pub struct MemberLedger {
    /// 代次取消信号：装配在代次退出时 `cancel`；台账只观察它，从不取消它。
    generation: CancellationToken,
    /// 轮次取消信号：`cancel_all` 取消的就是它，因此 `drain` 不会连带作废代次信号。
    rounds: CancellationToken,
    /// 在途监控任务；每个任务对应一个已登记的轮次。
    tasks: JoinSet<()>,
    /// `(团队, 成员)` → 活跃轮次数；与监控任务共享，任务结束时由 [`RoundGuard`] 递减。
    counts: Arc<RoundCounts>,
    /// `(团队, 成员)` → 该成员每一轮的取消令牌；与监控任务共享，任务结束时由 [`RoundGuard`] 摘除。
    tokens: Arc<RoundTokens>,
    /// 任务运行时端口：代次/台账级取消时把仍在途的轮次的任务请求终止（见模块文档）。
    task_runtime: Arc<dyn TaskRuntimePort>,
    /// 是否已关闭；[`MemberLedger::drain`] 之后拒绝新轮次。
    closed: bool,
}

impl MemberLedger {
    /// 用代次取消信号与任务运行时端口构造一份空台账。
    ///
    /// 传入的令牌**不会被台账取消**（理由见模块文档的"两条取消令牌"）：装配取消它表示"这一代
    /// 结束了"，台账随之丢弃全部在途轮次；台账自己的 `cancel_all`/`drain` 只动它自持的轮次
    /// 令牌。
    ///
    /// 任务端口只用于取消分支：代次退出与 `drain` 在丢弃结算 future 之前按它 `stop` 本轮的
    /// 任务。宿主没有任务注册表时装配注入恒不可用的桩，取消分支因此只记 WARN（与登记路径的
    /// 降级一致）。
    pub fn new(signal: CancellationToken, task_runtime: Arc<dyn TaskRuntimePort>) -> Self {
        Self {
            generation: signal,
            rounds: CancellationToken::new(),
            tasks: JoinSet::new(),
            counts: Arc::default(),
            tokens: Arc::default(),
            task_runtime,
            closed: false,
        }
    }

    /// 登记一个已受理的轮次并启动监控任务；`settle` 在任务里被调用一次。
    ///
    /// 返回即表示轮次已记账：此刻 [`MemberLedger::running_rounds`] 已经能看到它。`settle` 要么
    /// 跑完（轮次正常结算），要么在取消时被丢弃（轮次没有结算）。
    ///
    /// # 错误
    ///
    /// [`MemberLedger::drain`] 之后调用返回 [`AgentTeamError::Internal`]，`detail` 为
    /// `the member ledger is closed`。调用方应在此之前就拒绝对新轮次的受理；台账的这一道返回
    /// 是最后一道防线。
    pub fn spawn(
        &mut self,
        round: MemberRound,
        settle: SettleFuture,
    ) -> Result<(), AgentTeamError> {
        if self.closed {
            return Err(closed());
        }
        // 先回收已结束的任务：台账活到代次结束，任务结果留着不取会一直占内存。
        self.reap_finished();
        let key = RoundKey::new(&round.team_name, &round.member_name);
        self.counts.increase(&key);
        // 每一轮一个独立、无子令牌的取消令牌：终止某个成员时只取消它自己的轮次。
        let (token_id, token) = self.tokens.register(&key);
        let guard = RoundGuard::new(
            Arc::clone(&self.counts),
            Arc::clone(&self.tokens),
            key,
            token_id,
        );
        let generation = self.generation.clone();
        let rounds = self.rounds.clone();
        let task_runtime = Arc::clone(&self.task_runtime);
        self.tasks.spawn(monitor_round(
            round,
            settle,
            generation,
            rounds,
            token,
            guard,
            task_runtime,
        ));
        Ok(())
    }

    /// 当前活跃轮次数（诊断与测试用）。
    ///
    /// 计数在 `spawn` 提交时加一、监控任务结束时减一，因此它回答的是"还有几轮在后台推进"，不是
    /// "历史上跑过几轮"。
    pub fn running_rounds(&self, team_name: &str, member_name: &str) -> u32 {
        self.counts.count(&RoundKey::new(team_name, member_name))
    }

    /// 台账是否已关闭：`drain` 之后为真，此后 [`MemberLedger::spawn`] 一律拒绝。
    ///
    /// 生命周期层用它**在**建会话与提交输入**之前**先判断一次，避免为一次必然被拒的轮次留下
    /// 无人监控的运行。
    pub fn is_closed(&self) -> bool {
        self.closed
    }

    /// 代次信号是否已取消：装配已经宣布这一代结束（无论是否 drain 过）。
    ///
    /// 与 [`MemberLedger::is_closed`] 分开：取消代次只结束在途轮次，台账仍然开着（`drain` 才是
    /// 关闭点）。生命周期层用它拒绝**取消之后**的新受理——新建会话与提交输入在已经退出的代次上
    /// 只会变成无人推进的运行。
    pub fn is_cancelled(&self) -> bool {
        self.generation.is_cancelled()
    }

    /// 取消所有监控任务（幂等）。
    ///
    /// 只取消台账自持的轮次令牌：在途轮次各自结束，代次信号不受影响。已经结束的任务不受影响，
    /// 把它们回收掉仍要等 [`MemberLedger::drain`] 或下一次 `spawn`。
    pub fn cancel_all(&self) {
        self.rounds.cancel();
    }

    /// 只取消某个成员在途轮次的令牌，返回**本次真正取消**的轮次数（幂等）。
    ///
    /// 每个轮次在登记时各持一个独立、无子令牌的 [`CancellationToken`]，按 `(团队, 成员)` 归档；
    /// 这里只把它们逐个取消，因此其他成员的轮次照常推进，台账级令牌与代次信号都不受影响。与
    /// [`MemberLedger::cancel_all`] 一样只需要 `&self`：变更由台账内部的锁完成，调用方不需要独占
    /// 台账。
    ///
    /// 已经取消过的令牌不重复计数：第二次调用返回 0。已经结束的轮次在监控任务退出时就把令牌摘掉
    /// 了，因此不会出现在计数里；`cancel_member` 与轮次收场之间的竞态可能让某个令牌在取消的同时
    /// 被摘除，那一次仍算在返回值里（调用方只需要"尝试过终止"这个事实）。
    ///
    /// 终止路径在 `abort`/`dispose` 之前调用它（见 [`super::shutdown`]）：先让轮次停止推进，再收场
    /// 会话。取消可能落在结算已经开始的窗口里，因此仍会留下部分结算（见模块文档）。
    pub fn cancel_member(&self, team_name: &str, member_name: &str) -> usize {
        self.tokens
            .cancel_member(&RoundKey::new(team_name, member_name))
    }

    /// 等待所有监控任务结束（幂等；此后再 spawn 返回错误）。
    ///
    /// 顺序固定：置 `closed` → [`MemberLedger::cancel_all`] → join 全部任务。先取消再 join 是必须
    /// 的：一个挂起的 `wait_submission` 不会自己返回，只有取消才能让轮次及时收场。
    ///
    /// 单个任务没有干净结束（恐慌）只记一条 WARN：台账的结论是"这些轮次都不在了"，而某个任务的
    /// 恐慌已经由运行时上报过，再把它变成调用方的失败没有额外信息。返回值因此恒为 `Ok(())`；
    /// 保留 `Result` 是为了让调用方按"可能失败"的方式编排（与契约里其他关闭动作一致）。
    pub async fn drain(&mut self) -> Result<(), AgentTeamError> {
        let tasks = self.close();
        join_rounds(tasks).await;
        Ok(())
    }

    /// 关闭台账并**取走**在途监控任务（同步步骤）；join 交给 [`join_rounds`]。
    ///
    /// 拆成同步关闭 + 锁外 join，是因为生产装配把台账放进 `std::sync::Mutex`（终止路径要在同步
    /// 上下文里按成员取消轮次，见 [`super::shutdown`]）：`std::sync::MutexGuard` 不能跨 `await`，
    /// 所以"置关闭 + 取消 + 取走任务集合"必须在锁内一次做完，等待由调用方在锁外完成。
    ///
    /// 幂等：第二次调用取回一个空集合。
    pub(super) fn close(&mut self) -> JoinSet<()> {
        self.closed = true;
        self.cancel_all();
        std::mem::take(&mut self.tasks)
    }

    /// 回收已经结束的监控任务；只取结果，不等待。
    fn reap_finished(&mut self) {
        while let Some(joined) = self.tasks.try_join_next() {
            if let Err(error) = joined {
                agent_telemetry::event!(
                    Warn,
                    "a finished member round monitor did not finish cleanly",
                );
                tracing::warn!(
                    target: crate::LOG_TARGET,
                    cancelled = error.is_cancelled(),
                    panicked = error.is_panic(),
                    "a finished member round monitor did not finish cleanly"
                );
            }
        }
    }
}

/// 等待一组已被 [`MemberLedger::close`] 取走的监控任务结束。
///
/// 单个任务没有干净结束（恐慌）只记一条 WARN：台账的结论是"这些轮次都不在了"，而某个任务的
/// 恐慌已经由运行时上报过，再把它变成调用方的失败没有额外信息。
///
/// 调用方必须已经把这些任务从台账里取走（`close` 的返回值）——本函数只等待，不再关闭台账。
pub(crate) async fn join_rounds(mut tasks: JoinSet<()>) {
    while let Some(joined) = tasks.join_next().await {
        if let Err(error) = joined {
            agent_telemetry::event!(Warn, "a member round monitor did not finish cleanly");
            tracing::warn!(
                target: crate::LOG_TARGET,
                cancelled = error.is_cancelled(),
                panicked = error.is_panic(),
                "a member round monitor did not finish cleanly"
            );
        }
    }
}

/// 一个监控任务的执行体：结算 future 与三个取消信号赛跑，谁先结束轮次就归谁。
///
/// `guard` 在这个任务结束时（正常返回或被丢弃）递减计数并摘除本轮令牌；它作为参数接收，因此恐慌
/// 展开时也会被丢弃——计数不会因为某个轮次炸掉而永久偏移，令牌也不会留在台账里。
///
/// 代次与台账级取消在丢弃结算 future 之前先把本轮的**任务**请求终止（`CancelOrigin::Shutdown`）：
/// 这条路没有 `ShutdownCoordinator` 的收敛步骤，不在这里 stop 就会留下一个永远 `Running` 的任务。
/// 成员级取消不 stop——终止链路自己会按名册编号请求 `stop`。
async fn monitor_round(
    round: MemberRound,
    settle: SettleFuture,
    generation: CancellationToken,
    rounds: CancellationToken,
    member: CancellationToken,
    guard: RoundGuard,
    task_runtime: Arc<dyn TaskRuntimePort>,
) {
    tokio::select! {
        () = settle => {}
        () = generation.cancelled() => {
            stop_registered_task(
                task_runtime.as_ref(),
                &round.team_name,
                &round.member_name,
                round.task_id.as_ref(),
                CancelOrigin::Shutdown,
            );
            warn_cancelled(&round);
        }
        () = rounds.cancelled() => {
            stop_registered_task(
                task_runtime.as_ref(),
                &round.team_name,
                &round.member_name,
                round.task_id.as_ref(),
                CancelOrigin::Shutdown,
            );
            warn_cancelled(&round);
        }
        () = member.cancelled() => warn_member_cancelled(&round),
    }
    drop(guard);
}

/// 请求终止一轮登记的任务；没有编号或取消失败时只记 WARN。
///
/// 取消是尽力而为的收场：代次退出时任务运行时可能已经先退役，`stop` 失败只说明"没有可确认的
/// 终止"，不改写台账结论、也不阻断 drain。回调里只放团队与成员名，不放会话或提交标识。
pub(crate) fn stop_registered_task(
    task_runtime: &dyn TaskRuntimePort,
    team_name: &str,
    member_name: &str,
    task_id: Option<&TaskId>,
    origin: CancelOrigin,
) {
    let Some(task_id) = task_id else {
        return;
    };
    if let Err(error) = task_runtime.stop(task_id, origin) {
        agent_telemetry::event!(
            Warn,
            "the task of an abandoned member round could not be stopped"
        );
        tracing::warn!(
            target: crate::LOG_TARGET,
            team_name,
            member_name,
            code = crate::error::task_error(error).code(),
            "the task of an abandoned member round could not be stopped"
        );
    }
}

/// 记一条"轮次被成员终止取消"的诊断：只带团队与成员名，不带会话标识与提交标识。
///
/// 与代次/台账级取消分开记，是因为它们的来路不同：这一条只会在
/// [`MemberLedger::cancel_member`] 之后出现（成员终止），前两条是整代或整本台账的关闭。
fn warn_member_cancelled(round: &MemberRound) {
    agent_telemetry::event!(
        Warn,
        "a member round was cancelled before it finished because its member is being terminated",
    );
    tracing::warn!(
        target: crate::LOG_TARGET,
        team_name = %round.team_name,
        member_name = %round.member_name,
        "a member round was cancelled before it finished because its member is being terminated"
    );
}

/// 记一条"轮次被取消"的诊断：只带团队与成员名，不带会话标识与提交标识。
///
/// 取消是正常路径（代次退出、成员终止），因此是 WARN 而不是 ERROR。措辞刻意只说"取消先于完成"，
/// 不说"没有副作用"：取消落在结算开始之后时，档案与汇报可能只写了一部分（见模块文档）。
fn warn_cancelled(round: &MemberRound) {
    agent_telemetry::event!(
        Warn,
        "a member round was cancelled before it finished; a partially settled round is possible",
    );
    tracing::warn!(
        target: crate::LOG_TARGET,
        team_name = %round.team_name,
        member_name = %round.member_name,
        "a member round was cancelled before it finished; a partially settled round is possible"
    );
}

/// 台账关闭后的固定错误：文案是稳定的一句话，调用方按 [`AgentTeamError::code`] 判断。
fn closed() -> AgentTeamError {
    AgentTeamError::Internal {
        detail: LEDGER_CLOSED.to_owned(),
    }
}

/// 计数键：团队名 + 成员名。团队内成员名唯一，因此它就是"一个成员的活跃轮次"。
#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
struct RoundKey {
    /// 团队名。
    team_name: String,
    /// 成员名。
    member_name: String,
}

impl RoundKey {
    /// 用团队名与成员名拼一个键。
    fn new(team_name: &str, member_name: &str) -> Self {
        Self {
            team_name: team_name.to_owned(),
            member_name: member_name.to_owned(),
        }
    }
}

/// 按 `(团队, 成员)` 统计的活跃轮次数；多个监控任务共享同一份。
///
/// 计数归零即删键：一支团队解散、成员全部收场后这张表回到空，不会留下"曾经有过几轮"的历史。
#[derive(Default)]
struct RoundCounts {
    /// 每个 `(团队, 成员)` 的活跃轮次数；只保存非零项。
    by_member: Mutex<BTreeMap<RoundKey, u32>>,
}

impl RoundCounts {
    /// 给一个键加一轮。饱和加：`u32` 打满之后不再回绕成 0（那会把"还有轮次"读成"没有轮次"）。
    fn increase(&self, key: &RoundKey) {
        let mut counts = lock(&self.by_member);
        let count = counts.entry(key.clone()).or_insert(0);
        *count = count.saturating_add(1);
    }

    /// 给一个键减一轮；归零即删键，键本来就不在时什么也不做。
    fn decrease(&self, key: &RoundKey) {
        let mut counts = lock(&self.by_member);
        let Some(count) = counts.get_mut(key) else {
            return;
        };
        *count = count.saturating_sub(1);
        if *count == 0 {
            counts.remove(key);
        }
    }

    /// 一个键当前有几轮；没有记录时是 0。
    fn count(&self, key: &RoundKey) -> u32 {
        lock(&self.by_member).get(key).copied().unwrap_or(0)
    }
}

/// 每一轮一个取消令牌，按 `(团队, 成员)` 归档。
///
/// 令牌是独立创建的（`CancellationToken` 没有父子令牌），因此取消一个成员不会连带取消其他成员，
/// 也不会碰台账级令牌与代次信号。每个条目带一个台账内唯一的编号：监控任务退出时按 `(键, 编号)`
/// 摘除，不会误删同一成员后来登记的新轮次。
#[derive(Default)]
struct RoundTokens {
    /// `(团队, 成员)` → 该成员在途轮次的令牌；只保存非空项。
    by_member: Mutex<BTreeMap<RoundKey, Vec<RoundToken>>>,
    /// 令牌编号分配器；编号只在台账内唯一。
    next_id: AtomicU64,
}

impl RoundTokens {
    /// 登记一轮并返回它的编号与令牌（调用方把令牌交给监控任务）。
    fn register(&self, key: &RoundKey) -> (u64, CancellationToken) {
        let token = CancellationToken::new();
        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        lock(&self.by_member)
            .entry(key.clone())
            .or_default()
            .push(RoundToken {
                id,
                token: token.clone(),
            });
        (id, token)
    }

    /// 取消一个成员在途轮次的令牌，返回本次真正取消的轮次数。
    ///
    /// 已经取消过的令牌不重复计数：`cancel_member` 可以被重复调用（终止是幂等的），第二次
    /// 返回 0 比把旧轮次再数一遍更诚实。
    fn cancel_member(&self, key: &RoundKey) -> usize {
        let by_member = lock(&self.by_member);
        let Some(tokens) = by_member.get(key) else {
            return 0;
        };
        let mut cancelled = 0usize;
        for entry in tokens {
            if !entry.token.is_cancelled() {
                entry.token.cancel();
                cancelled = cancelled.saturating_add(1);
            }
        }
        cancelled
    }

    /// 摘除一轮的令牌；键空了就删键，台账不随成员轮次无限长下去。
    fn remove(&self, key: &RoundKey, id: u64) {
        let mut by_member = lock(&self.by_member);
        let Some(tokens) = by_member.get_mut(key) else {
            return;
        };
        tokens.retain(|entry| entry.id != id);
        if tokens.is_empty() {
            by_member.remove(key);
        }
    }
}

/// 一个在途轮次的令牌条目。
struct RoundToken {
    /// 台账内唯一的编号，监控任务结束时按它摘除。
    id: u64,
    /// 这一轮自己的取消令牌（没有子令牌）。
    token: CancellationToken,
}

/// 一个轮次的计数与令牌守卫：任务结束时递减一次并摘除本轮令牌，`Drop` 保证正常返回、取消与
/// 恐慌三条路都走同一条。
struct RoundGuard {
    /// 与台账共享的计数表。
    counts: Arc<RoundCounts>,
    /// 与台账共享的令牌表。
    tokens: Arc<RoundTokens>,
    /// 这个守卫对应的键。
    key: RoundKey,
    /// 这个守卫对应的轮次令牌编号。
    token_id: u64,
}

impl RoundGuard {
    /// 用计数表、令牌表与键构造守卫；构造之后不再加数（加数由 `spawn` 在提交时做）。
    fn new(
        counts: Arc<RoundCounts>,
        tokens: Arc<RoundTokens>,
        key: RoundKey,
        token_id: u64,
    ) -> Self {
        Self {
            counts,
            tokens,
            key,
            token_id,
        }
    }
}

impl Drop for RoundGuard {
    /// 任务结束：该成员的活跃轮次数减一，并摘除这一轮的令牌。
    fn drop(&mut self) {
        self.counts.decrease(&self.key);
        self.tokens.remove(&self.key, self.token_id);
    }
}

#[cfg(test)]
#[path = "../../tests/unit/team/members/tests.rs"]
mod tests;
