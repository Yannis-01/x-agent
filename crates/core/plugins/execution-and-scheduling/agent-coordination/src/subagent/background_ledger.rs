//! 后台监控台账：等已受理的后台运行收场，并把终态结算到任务登记簿与派发台账。
//!
//! # 为什么需要它
//!
//! 后台与继承型执行在 `run_agent` 受理后立刻返回；如果没有谁继续等 `wait_submission`，任务
//! 登记簿里的记录会永远停在 `Running`。本台账就是这条链路的唯一等待方：受理成功后
//! [`BackgroundLedger::track`] 起一个监控任务，等运行时交付终态，然后在**一个写锁内**决定这次
//! 收场写什么（[`SubagentResults::settle_background`]）：
//!
//! - 先回答**报告归属**：报告里的提交标识不是记录当前那次运行的（同一条记录已被续命重新打开），
//!   结论是 `Stale`——什么都不写、也不 `finish`；
//! - 否则按**运行报告**写 `Completed`/`Failed`/`Terminated`，并（且仅在这时）用一次
//!   [`TaskRuntimePort::finish`] 把任务结算成同一终态；
//! - 若终止方已经认领（`terminating`），记录写 `Terminated` 且**不** `finish`——任务登记簿的
//!   终态由终止链路的 `stop` 产生；
//! - 记录早已收场时什么也不写。
//!
//! 台账自己**不**调用 [`SubagentResults::notify_terminal`]：派发记录由 `settle_background` 在同
//! 一个写锁内写入，这样“归属 vs 认领 vs 报告”的裁决才是原子的。
//!
//! # 报告归属（同一条记录上的第二次运行）
//!
//! 续命是同一子代理身份上的新一次运行：`ResultLayer::begin_resume` 把已收场的记录重新打开为
//! `Running`，随后写上新运行的提交标识。上一次运行的监控仍挂在 `wait_submission` 上时，它迟早会
//! 收到**上一次**的报告；如果只按 `agent_id` 结算，那份迟到的报告会把正在跑的新运行记成结束，
//! 还会用旧任务句柄 `finish` 一次。因此 `settle_background` 在写锁内比较记录里的提交标识与本次
//! 等待的标识，不匹配即 `Stale`：不写记录、不结算任务，本条监控就此结束（新运行的收场方负责它的
//! 终态）。
//!
//! 记录里还没有提交标识时按“无法证伪”接受报告：受理与写回标识之间只有一个窗口，误拒会让一次
//! 真实收场落空。
//!
//! # 谁拥有什么
//!
//! 台账只拥有"在途监控任务"这一件事，持有 [`tokio::task::JoinSet`]。它**不**持有每条任务的
//! 状态副本、摘要或输出位置：状态在任务登记簿里，派发记录在结果层里，重复缓存只会制造第二个
//! 事实源。一条监控任务需要的全部输入（运行时、结果层、任务句柄、提交标识、代理与会话标识）
//! 在 [`BackgroundLedger::track`] 时一次给全，此后台账不再读它们。
//!
//! 进度上报表（[`SubagentProgress`]）是唯一的例外：监控任务在收场时**删除**它的表项
//! （[`SubagentProgress::forget`]）。表项由执行层在提交运行之前写入，但"这次运行什么时候结束"
//! 只有监控任务知道——取消分支、报告分支与等待出错分支都会经过它，因此后台与继承型的删除点放在
//! 这里才不会留下没人清理的表项。同步前台没有监控任务，它由执行层自己在等待返回后删除。台账只
//! 删除、不写入，也不读表里的内容。
//!
//! # 终态由报告决定，不由 `finish` 的返回值决定
//!
//! 适配器返回的是本次**请求**的终态，而登记簿里实际记录的状态在并发 `stop` 抢先时是另一回事。
//! 把返回值当成事实会制造第二个事实源，因此台账只看运行报告：状态、摘要与失败分类都来自
//! `outcome::project_outcome`，`finish` 的返回值被丢弃。被 `stop` 抢先的任务在
//! 登记簿里保持被终止的终态，那不是本层能改写的历史。
//!
//! # 终止认领优先于运行报告
//!
//! 一个正在跑的后台运行可能同时收到运行报告与终止请求。谁写终态不能取决于两个异步任务谁先被
//! 调度，否则同一次终止有时记 `Terminated`、有时记 `Completed`。裁决点是记录上的
//! `terminating` 标记：终止链路在 `abort` 之前置位，本台账在写任何终态之前与它同一个写锁内
//! 复读（[`SubagentResults::settle_background`]）。认领先到 → 记录写 `Terminated`，任务登记簿
//! 的终态交给终止链路的 `stop`，**本层不再 `finish`**；报告先到 → 记录与任务都按报告结算，
//! 之后的终止只做幂等返回。
//!
//! 派发记录的结算只表达"这次运行跑完了没有"：`Completed`、`Failed` 或（被认领时）`Terminated`，
//! 不会凭空写一个与终止链路矛盾的状态。
//!
//! # 等待出错按失败结算，且只结算一次
//!
//! `wait_submission` 返回错误时没有报告可看。**未**被终止认领时，台账按 `Failed` 结算任务
//! （摘要固定 `the background run could not be awaited`）并把派发记录写成 `Failed`；若终止方
//! 已经认领，则记录维持 `Terminated`、任务由终止链路的 `stop` 收场，本层不 `finish`。两种分支
//! 各记一条如实说明的 WARN。此后不再重试——监控任务只跑一次，也就只有一次结算。
//!
//! # “记录不存在”与“记录读不出来”是两件事
//!
//! 结算读记录时只把 [`AgentCoordinationError::AgentNotFound`] 当成“没有可写的对象”，此时任务端口
//! 仍按报告结算（任务不能悬着）。其余错误——台账文件损坏、读取被取消——**不**结算任务：读不出
//! 记录不等于这次运行收场了，把一次仍在推进的运行登记成完成，重启后它还会被投影成“进程崩溃”，
//! 凭空造出一个恢复候选。这种结论只记一条 WARN，任务留给宿主关闭与任务注册表自己的清理路径。
//!
//! # 取消与代次退出
//!
//! 台账观察代次令牌（装配在代次退出时 `cancel`），并自持一个台账级令牌供
//! [`BackgroundLedger::cancel_all`]。取消是协作式的：监控任务在 `select!` 里与两个令牌赛跑，
//! 取消即丢弃 `wait_submission` future（这一次运行不再结算）；[`BackgroundLedger::drain`] 在
//! 锁内关闭台账、取消令牌并取走任务集合，然后在锁外 join 全部任务。**没有超时、没有游离任务**：
//! 一个挂起的等待只有被取消才会返回，因此代次退出一定会结束。关闭之后
//! [`BackgroundLedger::track`] 一律拒绝（`the background ledger is closed`），避免关闭之后又起
//! 一个没人 join 的监控任务。
//!
//! 被取消的运行没有收场报告，台账**不**伪造一个 `Failed`：任务登记簿的收场属于宿主关闭与任务
//! 注册表自己的清理路径。取消只留下一条 WARN，说明"这次监控先于结算结束"。
//!
//! # 报告优先于取消
//!
//! `select!` 的第一个分支是等待终态：取消与报告同时就绪时，先落地的报告仍然会被结算。代次退出
//! 期间的这次结算不会让任务悬着，也不会把已经交付的终态丢掉；取消只结束**还没有**结果的等待。

use std::sync::{Arc, Mutex};

use agent_coordination_contracts::AgentCoordinationError;
use agent_coordination_contracts::ports::{
    TaskHandle, TaskRuntimePort, TaskTerminalResult, TaskTerminalStatus,
};
use agent_coordination_contracts::subagent::SubagentStatus;
use agent_coordination_contracts::{SubagentWorkspacePort, WorkspaceLease};
use agent_runtime_contracts::execution_and_scheduling::{
    AgentError, SubmissionId, SubmissionOutcome, SubmissionReport, UsageSummary,
};
use agent_runtime_contracts::services::execution_and_scheduling::AgentRuntimeService;
use core_contracts::{AgentId, CancellationToken, SessionId};
use tokio::task::JoinSet;

use crate::subagent::isolation;
use crate::subagent::outcome::project_outcome;
use crate::subagent::progress::SubagentProgress;
use crate::subagent::result::{BackgroundSettlement, SubagentResults};
use crate::team::lock;

/// 台账关闭后 [`BackgroundLedger::track`] 的固定说明。
const LEDGER_CLOSED: &str = "the background ledger is closed";

/// 等待终态失败时写进任务登记簿的固定摘要：调用方据此区分"没跑起来"和"跑完失败"。
const WAIT_FAILED_SUMMARY: &str = "the background run could not be awaited";

/// 后台监控台账：持有在途监控任务，代次退出时可取消并 join。
///
/// 三个不可变依赖都是一次性注入的：代次令牌只观察、台账令牌由自己取消、任务端口用来结算。
/// 唯一的可变状态是受锁保护的任务集合（含关闭标记）——关闭与登记在同一把锁里，因此"drain 之后
/// 又起一个监控"不可能发生。
///
/// 不实现 `Clone`：台账是监控任务的唯一所有者，复制一份会让"谁来 drain"变得含糊；装配用
/// `Arc<BackgroundLedger>` 共享同一份。
pub struct BackgroundLedger {
    /// 代次取消信号：装配在代次退出时 `cancel`；台账只观察它，从不取消它。
    generation: CancellationToken,
    /// 台账级取消信号：[`BackgroundLedger::cancel_all`] 取消的就是它，因此不会连带作废代次信号。
    rounds: CancellationToken,
    /// 任务运行时端口：监控任务结束时按终态结算登记簿。
    task_runtime: Arc<dyn TaskRuntimePort>,
    /// 进度上报表：监控任务收场时删除这次运行的表项（只删，不写也不读）。
    progress: Arc<SubagentProgress>,
    /// 隔离工作副本端口：运行收场后按它收尾（无变更删除、有变更保留）。
    workspace: Arc<dyn SubagentWorkspacePort>,
    /// 在途监控任务与关闭标记；两者由同一把锁保护，见类型文档。
    monitors: Mutex<Monitors>,
}

impl BackgroundLedger {
    /// 用代次取消信号、任务运行时端口、进度上报表与隔离工作副本端口构造一份空台账。
    ///
    /// 传入的令牌**不会被台账取消**：装配取消它表示"这一代结束了"，台账随之丢弃全部在途监控。
    /// 任务端口、进度上报表与工作副本端口在构造时注入而不是每次 `track` 传入：它们是整份台账
    /// 共用的出口，不是单条任务的状态，放进构造能让每条任务的入参只保留"这一次运行"需要的东西。
    pub fn new(
        signal: CancellationToken,
        task_runtime: Arc<dyn TaskRuntimePort>,
        progress: Arc<SubagentProgress>,
        workspace: Arc<dyn SubagentWorkspacePort>,
    ) -> Self {
        Self {
            generation: signal,
            rounds: CancellationToken::new(),
            task_runtime,
            progress,
            workspace,
            monitors: Mutex::new(Monitors {
                tasks: JoinSet::new(),
                closed: false,
            }),
        }
    }

    /// 登记一次已受理的运行并启动监控任务。
    ///
    /// `runtime` 用来等待终态，`results` 是派发台账的写入口，`handle` 与 `submission` 是这次运行
    /// 在任务登记簿与运行时里的凭据，`agent_id` 是派发记录的键，`session_id` 是 `wait_submission`
    /// 定位实例的会话。继承型里后两者**同值**（分叉出来的子会话标识）：执行层在分叉之后把派发
    /// 记录迁到该标识上，台账因此用同一个键等终态、结算记录。
    ///
    /// `parent_session` 是**派发记录所在的父会话**：记录落在
    /// `{session_data_dir(parent_session)}/subagents/` 下，收场时靠它定位盘上的那份记录
    /// （终止链路可能已经抢先写好终态并把记录移出内存）。它不等于 `session_id`：继承型的运行
    /// 落在分叉出来的子会话上，但记录属于派发它的父会话。
    ///
    /// `lease` 是这次运行的隔离工作副本（未请求隔离时为 `None`）：运行收场后由监控任务收尾，
    /// 无未提交变更则删除、有变更则保留。运行被取消或报告属于上一次运行时不收尾——前者运行可能
    /// 还在推进，后者副本归新运行使用。
    ///
    /// 返回即表示任务已提交到监控集合；此后的推进与收场都发生在监控任务里，调用方拿到的只是
    /// 受理的事实。
    ///
    /// # 错误
    ///
    /// [`BackgroundLedger::drain`] 之后调用返回 [`AgentCoordinationError::Internal`]，`detail` 为
    /// `the background ledger is closed`。执行层据此只记一条 WARN：运行已经受理，台账写不进去
    /// 不该把派发改成失败。
    #[allow(clippy::too_many_arguments)]
    pub fn track(
        &self,
        runtime: Arc<AgentRuntimeService>,
        results: Arc<dyn SubagentResults>,
        handle: TaskHandle,
        submission: SubmissionId,
        agent_id: AgentId,
        session_id: SessionId,
        parent_session: SessionId,
        lease: Option<WorkspaceLease>,
    ) -> Result<(), AgentCoordinationError> {
        let mut monitors = lock(&self.monitors);
        if monitors.closed {
            return Err(closed());
        }
        // 顺手回收已经结束的监控任务：台账活到代次结束，结果留着不取会一直占内存。
        while let Some(joined) = monitors.tasks.try_join_next() {
            warn_unclean(&joined);
        }
        let run = MonitoredRun {
            handle,
            submission,
            agent_id,
            session_id,
            parent_session,
            lease,
        };
        monitors.tasks.spawn(monitor_run(
            runtime,
            results,
            Arc::clone(&self.task_runtime),
            Arc::clone(&self.progress),
            Arc::clone(&self.workspace),
            self.generation.clone(),
            self.rounds.clone(),
            run,
        ));
        Ok(())
    }

    /// 登记一次静默 fork 并启动无任务监控。
    ///
    /// 静默形态不登记任务，因此监控只等 `wait_submission` 的终态，把状态与摘要写回内存派发记录；
    /// 不碰任务端口，也不触发任何通知事件。取消语义与 [`BackgroundLedger::track`] 相同。
    /// `lease` 与 [`BackgroundLedger::track`] 同一口径：收场后收尾，取消或迟到报告时不收尾。
    ///
    /// # 错误
    ///
    /// [`BackgroundLedger::drain`] 之后调用返回 [`AgentCoordinationError::Internal`]，`detail` 为
    /// `the background ledger is closed`；执行层只记一条 WARN，受理结果不变。
    #[allow(clippy::too_many_arguments)]
    pub fn track_silent(
        &self,
        runtime: Arc<AgentRuntimeService>,
        results: Arc<dyn SubagentResults>,
        submission: SubmissionId,
        agent_id: AgentId,
        session_id: SessionId,
        parent_session: SessionId,
        lease: Option<WorkspaceLease>,
    ) -> Result<(), AgentCoordinationError> {
        let mut monitors = lock(&self.monitors);
        if monitors.closed {
            return Err(closed());
        }
        while let Some(joined) = monitors.tasks.try_join_next() {
            warn_unclean(&joined);
        }
        let run = SilentRun {
            submission,
            agent_id,
            session_id,
            parent_session,
            lease,
        };
        monitors.tasks.spawn(monitor_silent(
            runtime,
            results,
            Arc::clone(&self.workspace),
            self.generation.clone(),
            self.rounds.clone(),
            run,
        ));
        Ok(())
    }
    ///
    /// 只取消台账自持的令牌：代次信号不受影响，已经结束的任务也不受影响（它们的回收仍要等
    /// [`BackgroundLedger::drain`] 或下一次 `track`）。
    pub fn cancel_all(&self) {
        self.rounds.cancel();
    }

    /// 关闭台账、取消全部监控并等待它们结束（幂等）。
    ///
    /// 顺序固定：置关闭 → 取消 → join。先取消再 join 是必须的：一个挂起的 `wait_submission` 不会
    /// 自己返回，只有取消才能让监控任务及时收场。关闭与取走任务在同一把锁内完成，因此之后到来的
    /// [`BackgroundLedger::track`] 不会再起一个没人 join 的任务。
    ///
    /// join **没有超时**：被取消的等待一定会返回，代次退出因此一定会结束，但会一直等到各监控任务
    /// 真的退出为止。单个监控任务没有干净结束（恐慌）只记一条 WARN——它的恐慌已经由运行时上报，
    /// 再变成调用方的失败没有额外信息。
    pub async fn drain(&self) {
        let tasks = {
            let mut monitors = lock(&self.monitors);
            monitors.closed = true;
            self.cancel_all();
            std::mem::take(&mut monitors.tasks)
        };
        join_monitors(tasks).await;
    }
}

/// 一条在途运行的凭据：只有监控任务持有，台账本身不保留副本。
struct MonitoredRun {
    /// 任务句柄：`finish` 的入参。
    handle: TaskHandle,
    /// 运行时的提交标识：`wait_submission` 的入参。
    submission: SubmissionId,
    /// 派发记录的键：终态通知按它定位。
    agent_id: AgentId,
    /// 运行所在的会话：等待终态按它定位实例。
    session_id: SessionId,
    /// 派发记录所属的父会话：收场时按它定位盘上的那份记录（记录已离开内存时用）。
    parent_session: SessionId,
    /// 这次运行的隔离工作副本；未请求隔离时为 `None`，收场后收尾。
    lease: Option<WorkspaceLease>,
}

/// 一条静默 fork 的凭据：没有任务句柄，只有等待与结算需要的标识。
struct SilentRun {
    /// 运行时的提交标识：`wait_submission` 的入参。
    submission: SubmissionId,
    /// 派发记录的键：终态按它写回内存。
    agent_id: AgentId,
    /// 运行所在的会话：等待终态按它定位实例。
    session_id: SessionId,
    /// 派发记录所属的父会话：内存淘汰按父会话统计。
    parent_session: SessionId,
    /// 这次运行的隔离工作副本；未请求隔离时为 `None`，收场后收尾。
    lease: Option<WorkspaceLease>,
}

/// 静默 fork 的监控：等终态后只写内存记录，不碰任务端口、不发任何通知。
///
/// 与 [`monitor_run`] 的差别只在收场：静默形态没有任务可 `finish/stop`，结算只走
/// [`SubagentResults::settle_background_classified`] 的内存分支（结果层按记录是否静默决定
/// 是否落盘与写元数据）。取消分支直接丢弃等待——没有报告就没有终态可写；被取消的运行不收尾
/// 工作副本，运行可能仍在推进。报告属于当前运行（含记录已缺失）时收尾工作副本。
async fn monitor_silent(
    runtime: Arc<AgentRuntimeService>,
    results: Arc<dyn SubagentResults>,
    workspace: Arc<dyn SubagentWorkspacePort>,
    generation: CancellationToken,
    rounds: CancellationToken,
    run: SilentRun,
) {
    let session_id = run.session_id.clone();
    let submission = run.submission.clone();
    tokio::select! {
        biased;
        report = runtime.api.wait_submission(&session_id, &submission) => {
            let settled = match report {
                Ok(report) => Settled::from_report(report),
                Err(error) => {
                    tracing::warn!(
                        agent_id = %run.agent_id,
                        code = error.code(),
                        "the silent fork could not be awaited; the record is settled as failed"
                    );
                    Settled::not_awaited()
                }
            };
            match results
                .settle_background_classified(
                    &run.parent_session,
                    &run.agent_id,
                    &run.submission,
                    settled.status,
                    settled.summary.as_deref(),
                    settled.error_type,
                )
                .await
            {
                // 报告属于上一次运行：续命已经把记录重新打开，本次不写任何东西，副本归新运行使用。
                Ok(BackgroundSettlement::Stale) => tracing::warn!(
                    agent_id = %run.agent_id,
                    "a stale silent fork report arrived for a run that was resumed; the record keeps the current run"
                ),
                // 报告属于当前运行（或记录已经收场）：运行结束，收尾工作副本。
                Ok(_) => isolation::release(&workspace, run.lease.clone()).await,
                // 记录缺失也说明这次运行不再由台账承载：副本没有继续存在的理由。
                Err(AgentCoordinationError::AgentNotFound { .. }) => {
                    tracing::warn!(
                        agent_id = %run.agent_id,
                        "the silent fork record is missing from the ledger; the run is settled"
                    );
                    isolation::release(&workspace, run.lease.clone()).await;
                }
                Err(error) => tracing::warn!(
                    agent_id = %run.agent_id,
                    code = error.code(),
                    "the silent fork record could not be settled in memory"
                ),
            }
        }
        () = generation.cancelled() => {}
        () = rounds.cancelled() => {}
    }
}

/// 受锁保护的监控集合：在途任务与关闭标记必须一起读写（见 [`BackgroundLedger`] 的类型文档）。
struct Monitors {
    /// 在途监控任务；每个任务对应一次已登记的后台运行。
    tasks: JoinSet<()>,
    /// 是否已关闭；[`BackgroundLedger::drain`] 之后拒绝新任务。
    closed: bool,
}

/// 等待一组已被 [`BackgroundLedger::drain`] 取走的监控任务结束。
async fn join_monitors(mut tasks: JoinSet<()>) {
    while let Some(joined) = tasks.join_next().await {
        warn_unclean(&joined);
    }
}

/// 一个监控任务的执行体：等待终态与两个取消信号赛跑，报告优先。
///
/// 报告分支放在最前面：取消与报告同时就绪时，已经交付的终态仍然会被结算（见模块文档）。取消
/// 分支只丢弃等待并记一条 WARN，不结算——没有报告就没有终态可言。
///
/// 无论走哪个分支，返回之前都要删除进度上报表里这次运行的表项：`wait_submission` 一旦返回，
/// 这次运行就不会再产生轮次（见模块文档"谁拥有什么"）；表项由执行层在提交运行之前写入。
async fn monitor_run(
    runtime: Arc<AgentRuntimeService>,
    results: Arc<dyn SubagentResults>,
    task_runtime: Arc<dyn TaskRuntimePort>,
    progress: Arc<SubagentProgress>,
    workspace: Arc<dyn SubagentWorkspacePort>,
    generation: CancellationToken,
    rounds: CancellationToken,
    run: MonitoredRun,
) {
    // 先把等待需要的两个标识克隆出来：`select!` 里的 future 只在等待期间借用它们，不借用 `run`。
    let session_id = run.session_id.clone();
    let submission = run.submission.clone();
    tokio::select! {
        biased;
        report = runtime.api.wait_submission(&session_id, &submission) => {
            match report {
                Ok(report) => settle_report(task_runtime.as_ref(), results.as_ref(), &workspace, &run, report).await,
                Err(error) => settle_wait_error(task_runtime.as_ref(), results.as_ref(), &workspace, &run, error).await,
            }
        }
        () = generation.cancelled() => warn_generation_cancelled(&run),
        () = rounds.cancelled() => warn_ledger_cancelled(&run),
    }
    progress.forget(&run.session_id);
}

/// 按运行报告结算：任务的终态、摘要与用量都来自报告。
async fn settle_report(
    task_runtime: &dyn TaskRuntimePort,
    results: &dyn SubagentResults,
    workspace: &Arc<dyn SubagentWorkspacePort>,
    run: &MonitoredRun,
    report: SubmissionReport,
) {
    settle(
        task_runtime,
        results,
        workspace,
        run,
        Settled::from_report(report),
    )
    .await;
}

/// 等待出错：按报告失败结算一次，并按实际走到的分支记一条 WARN。
///
/// 没有报告可看，摘要固定；但“按失败结算”只对未被认领的记录成立。终止方已经认领时记录写
/// `Terminated`、任务由终止链路的 `stop` 收场，本层不会 `finish`——文案必须如实说这一支，
/// 不能再声称“任务按失败结算了”。
async fn settle_wait_error(
    task_runtime: &dyn TaskRuntimePort,
    results: &dyn SubagentResults,
    workspace: &Arc<dyn SubagentWorkspacePort>,
    run: &MonitoredRun,
    error: AgentError,
) {
    let code = error.code();
    let path = settle(
        task_runtime,
        results,
        workspace,
        run,
        Settled::not_awaited(),
    )
    .await;
    match path {
        SettlePath::Reported | SettlePath::MissingRecord => tracing::warn!(
            agent_id = %run.agent_id,
            code,
            "the background run could not be awaited; the task is settled as failed"
        ),
        SettlePath::Terminated => tracing::warn!(
            agent_id = %run.agent_id,
            code,
            "the background run could not be awaited; the claimed termination stands and the task is left to the stop path"
        ),
        SettlePath::AlreadyTerminal => tracing::warn!(
            agent_id = %run.agent_id,
            code,
            "the background run could not be awaited; the dispatch record was already settled"
        ),
        SettlePath::Stale => tracing::warn!(
            agent_id = %run.agent_id,
            code,
            "the background run could not be awaited; the report belongs to a previous run that was resumed"
        ),
        SettlePath::Unreadable => tracing::warn!(
            agent_id = %run.agent_id,
            code,
            "the background run could not be awaited and its dispatch record could not be read; the task is left unsettled"
        ),
    }
}

/// [`settle`] 实际走了哪条分支：等待错误的诊断文案要说明“任务到底有没有被结算”。
enum SettlePath {
    /// 记录按运行报告写入，任务端口已 `finish`。
    Reported,
    /// 记录按终止认领写入 `Terminated`，任务端口没有结算。
    Terminated,
    /// 记录早已收场，本次什么都没写。
    AlreadyTerminal,
    /// 报告属于上一次运行：续命已经重新打开这条记录，本次什么都没写，任务端口也不结算。
    Stale,
    /// 派发记录缺失（`AgentNotFound`）：记录侧无对象可写，任务端口仍按报告结算。
    MissingRecord,
    /// 记录读不出来（台账文件损坏、fs 令牌已取消等），**不是**“记录不存在”：本次不写、不
    /// `finish`。把读失败当成收场会把一次仍在推进的运行记成结束，且重启后那条记录会被投影成
    /// “进程崩溃”，凭空造出一个恢复候选。
    Unreadable,
}

/// 结算的公共部分：先在一个写锁内决定记录终态（报告归属 → 终止认领 → 运行报告），再按结论结算
/// 任务端口。
///
/// 记录侧必须**先**写：报告归属与终止认领的裁决都要原子，因此判断与写入是同一次
/// `update_record`。任务端口只在裁决为“按报告结算”或“记录确实不存在”时 `finish`；被终止方认领
/// 的运行不再 `finish`，它的任务登记簿终态来自终止链路的 `stop`；报告属于上一次运行的（`Stale`）
/// 与记录读不出来的（`Unreadable`）都不结算——前者由新运行自己的收场方负责，后者根本没有可结算
/// 的事实。两次写入各只有一次尝试，失败只记 WARN——监控任务没有接收方，重试只会让同一条终态被
/// 结算两次。
///
/// 记录按父会话定位：终止链路可能已经把记录写成终态并移出内存，此时 `settle` 读到的是盘上那份
/// 记录，结论是“已经收场”而不是“缺失”——后者会指令调用方补一次 `finish`，把一次已经终止的
/// 运行登记成完成。
///
/// 隔离工作副本在**运行确实收场**的分支上收尾（`Reported`/`Terminated`/`AlreadyTerminal`/
/// `MissingRecord`）：收尾失败只记 WARN，不改写结算结论。`Stale`（报告属于上一次运行）与
/// `Unreadable`（记录读不出来，运行可能仍在推进）都不收尾。
async fn settle(
    task_runtime: &dyn TaskRuntimePort,
    results: &dyn SubagentResults,
    workspace: &Arc<dyn SubagentWorkspacePort>,
    run: &MonitoredRun,
    settled: Settled,
) -> SettlePath {
    match results
        .settle_background_classified(
            &run.parent_session,
            &run.agent_id,
            &run.submission,
            settled.status,
            settled.summary.as_deref(),
            settled.error_type,
        )
        .await
    {
        Ok(BackgroundSettlement::Reported) => {
            finish_task(task_runtime, run, &settled);
            // 运行已经收场：隔离工作副本按有无未提交变更收尾。
            isolation::release(workspace, run.lease.clone()).await;
            SettlePath::Reported
        }
        // 终止方已认领（本次已写 `Terminated`）或记录早已收场：任务登记簿的终态来自终止链路的
        // `stop`，这里不再 `finish`——`TaskTerminalStatus` 也没有“被终止”取值。运行已经结束，
        // 工作副本同样收尾。
        Ok(BackgroundSettlement::Terminated) => {
            isolation::release(workspace, run.lease.clone()).await;
            SettlePath::Terminated
        }
        Ok(BackgroundSettlement::AlreadyTerminal) => {
            isolation::release(workspace, run.lease.clone()).await;
            SettlePath::AlreadyTerminal
        }
        // 报告不属于记录的当前运行：续命已经把同一条记录重新打开，这份报告是上一次的迟到结论；
        // 工作副本归新运行使用，不能在这里收尾。
        Ok(BackgroundSettlement::Stale) => {
            tracing::warn!(
                agent_id = %run.agent_id,
                "a stale background report arrived for a run that was resumed; the record keeps the current run"
            );
            SettlePath::Stale
        }
        // 记录确实不在台账里：记录侧已无对象可写，但任务不能因此悬着，仍按报告结算任务端口。
        Err(AgentCoordinationError::AgentNotFound { .. }) => {
            tracing::warn!(
                agent_id = %run.agent_id,
                "the dispatch record of the settled background run is missing from the ledger"
            );
            finish_task(task_runtime, run, &settled);
            // 运行已经结束、记录也不在了：工作副本没有继续存在的理由，同样收尾。
            isolation::release(workspace, run.lease.clone()).await;
            SettlePath::MissingRecord
        }
        // 读不出来不等于收场：不写记录、也不结算任务，把结论留给别的路径（重启投影、宿主关闭）。
        // 工作副本同理不收尾：运行可能仍在推进。
        Err(error) => {
            tracing::warn!(
                agent_id = %run.agent_id,
                code = error.code(),
                "the dispatch record of the settled background run could not be read; the task is left unsettled"
            );
            SettlePath::Unreadable
        }
    }
}

/// 按一次结算结论写任务登记簿；返回值刻意丢弃，失败只记 WARN。
///
/// 任务端口只有 `Completed`/`Failed` 两档，因此 `Terminated` 与 `Failed` 一起落到 `Failed`：
/// “被终止”这件事在派发台账里如实记录，任务登记簿没有第三档可以表达它。
///
/// 返回值可能只是本次请求的终态（并发 `stop` 抢先时登记簿给出的是它自己的记录），因此它不能
/// 反过来决定派发记录的终态（见模块文档）。
fn finish_task(task_runtime: &dyn TaskRuntimePort, run: &MonitoredRun, settled: &Settled) {
    let status = if settled.status == SubagentStatus::Completed {
        TaskTerminalStatus::Completed
    } else {
        TaskTerminalStatus::Failed
    };
    let result = TaskTerminalResult {
        status,
        summary: settled.summary.clone(),
        usage: settled.usage.clone(),
    };
    if task_runtime.finish(&run.handle, result).is_err() {
        tracing::warn!(
            agent_id = %run.agent_id,
            "the settled background task could not be written to the task registry"
        );
    }
}

/// 一次结算的结论：派发记录的状态、摘要、失败分类与本次运行的用量。
///
/// 状态、摘要与分类来自 [`project_outcome`]（唯一的投影点）；用量只在这里补上，因为它属于任务
/// 登记簿而不是派发台账。
struct Settled {
    /// 写进派发台账的状态（`Completed` / `Failed` / `Terminated`）。
    status: SubagentStatus,
    /// 结果摘要；失败、无输出与取消时为 `None`。
    summary: Option<String>,
    /// 稳定失败分类；成功为 `None`。取值见 [`crate::subagent::outcome`] 的口径表。
    error_type: Option<&'static str>,
    /// 本次运行的用量；没有已执行报告时为 `None`。
    usage: Option<UsageSummary>,
}

impl Settled {
    /// 从提交报告得出结论：状态、摘要与分类交给投影层，只有用量由本层补上。
    ///
    /// 用量只在**成功**收场时登记：任务登记簿记的是“这次交付消耗了多少”，而失败、中断与取消的
    /// 运行没有交付结果；它们的消耗属于运行时的用量事实，不在这里重复。
    fn from_report(report: SubmissionReport) -> Self {
        let projection = project_outcome(&report.outcome);
        let usage = match &report.outcome {
            SubmissionOutcome::Executed(executed)
                if projection.status == SubagentStatus::Completed =>
            {
                Some(executed.usage.clone())
            }
            SubmissionOutcome::Executed(_)
            | SubmissionOutcome::CancelledBeforeStart
            | SubmissionOutcome::NotProcessed(_) => None,
        };
        Self {
            status: projection.status,
            summary: projection.summary,
            error_type: projection.error_type,
            usage,
        }
    }

    /// 等待终态时出错：没有报告可看，按失败结算，摘要固定。
    ///
    /// 不写失败分类：分类描述“运行为什么收场”，而这里连收场报告都没有，编一个分类只会让这条
    /// 记录看起来像一次已知原因的失败。
    fn not_awaited() -> Self {
        Self {
            status: SubagentStatus::Failed,
            summary: Some(WAIT_FAILED_SUMMARY.to_owned()),
            error_type: None,
            usage: None,
        }
    }
}

/// 记一条"监控被代次退出取消"的诊断：只带代理标识，不带会话标识与提交标识。
fn warn_generation_cancelled(run: &MonitoredRun) {
    tracing::warn!(
        agent_id = %run.agent_id,
        "a background run monitor was cancelled by the generation exit before the run settled"
    );
}

/// 记一条"监控被台账关闭取消"的诊断：与代次退出分开记，因为来路不同。
fn warn_ledger_cancelled(run: &MonitoredRun) {
    tracing::warn!(
        agent_id = %run.agent_id,
        "a background run monitor was cancelled by the ledger drain before the run settled"
    );
}

/// 一个监控任务没有干净结束（恐慌或被取消）时的固定告警。
///
/// 恐慌已经由运行时上报，这里只补"监控任务不在了"这个事实；取消是正常路径，因此措辞保持中性。
fn warn_unclean(joined: &Result<(), tokio::task::JoinError>) {
    if let Err(error) = joined {
        tracing::warn!(
            cancelled = error.is_cancelled(),
            panicked = error.is_panic(),
            "a background run monitor did not finish cleanly"
        );
    }
}

/// 台账关闭后的固定错误：文案是稳定的一句话，调用方按 [`AgentCoordinationError::code`] 判断。
fn closed() -> AgentCoordinationError {
    AgentCoordinationError::Internal {
        detail: LEDGER_CLOSED.to_owned(),
    }
}

#[cfg(test)]
#[path = "../../tests/unit/subagent/background_ledger/tests.rs"]
mod tests;
