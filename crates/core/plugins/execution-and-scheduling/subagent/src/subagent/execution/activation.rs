//! 在途 activation 表：等已受理的运行收场，并把终态结算到任务登记簿与派发台账。
//!
//! # 为什么需要它
//!
//! 后台、继承型与静默 fork 在 `run_agent` 受理后立刻返回；如果没有谁继续等 `wait_submission`，
//! 任务登记簿里的记录会永远停在 `Running`。同步形态没有这个窗口——它阻塞到子代理终态，结算就在
//! [`crate::subagent::execution::forms::sync`] 里原位完成——因此本表只服务“`execute` 已返回、
//! 运行还在飞”的那些形态。
//!
//! 受理成功后 [`Activations::track`]（或 [`Activations::track_silent`]）起一个监控任务，等运行时
//! 交付终态，然后在**一个写锁内**决定这次收场写什么（[`SubagentResults::settle_background`]）：
//!
//! - 先回答**报告归属**：报告里的提交标识不是记录当前那次运行的（同一条记录已被续命重新打开），
//!   结论是 `Stale`——什么都不写、也不 `finish`；
//! - 否则按**运行报告**写 `Completed`/`Failed`/`Terminated`，并（且仅在这时）用一次
//!   [`TaskRuntimePort::finish`] 把任务结算成同一终态；
//! - 若终止方已经认领（`terminating`），记录写 `Terminated` 且**不** `finish`——任务登记簿的
//!   终态由终止链路的 `stop` 产生；
//! - 记录早已收场时什么也不写。
//!
//! 本表自己**不**调用 [`SubagentResults::notify_terminal`]：派发记录由 `settle_background` 在同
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
//! 本表只拥有“在途监控任务”与关闭标记这一件事（[`tokio::task::JoinSet`] 加一个 `closed`），此外
//! 只有两个取消令牌。它**不**持有任何下游端口：运行时、结果层、任务端口、进度上报表与工作副本
//! 端口都由调用方在受理时随这次运行一起交给 [`TrackedRun`] / [`SilentRun`]，此后本表只把它们交给
//! 监控任务。它也不持有每条任务的状态副本、摘要或输出位置：状态在任务登记簿里，派发记录在结果层
//! 里，重复缓存只会制造第二个事实源。
//!
//! 进度上报表（[`SubagentProgress`]）是唯一的例外：监控任务在收场时**删除**它的表项
//! （[`SubagentProgress::forget`]）。表项由执行层在提交运行之前写入，但“这次运行什么时候结束”
//! 只有监控任务知道——取消分支、报告分支与等待出错分支都会经过它，因此后台、继承型与静默 fork 的
//! 删除点放在这里才不会留下没人清理的表项。同步前台没有监控任务，它由执行层自己在等待返回后删除。
//! 本表只删除、不写入，也不读表里的内容。
//!
//! # 终态由报告决定，不由 `finish` 的返回值决定
//!
//! 适配器返回的是本次**请求**的终态，而登记簿里实际记录的状态在并发 `stop` 抢先时是另一回事。
//! 把返回值当成事实会制造第二个事实源，因此本表只看运行报告：状态、摘要与失败分类都来自
//! [`project_outcome`]，`finish` 的返回值被丢弃。被 `stop` 抢先的任务在登记簿里保持被终止的终态，
//! 那不是本层能改写的历史。
//!
//! # 终止认领优先于运行报告
//!
//! 一个正在跑的后台运行可能同时收到运行报告与终止请求。谁写终态不能取决于两个异步任务谁先被
//! 调度，否则同一次终止有时记 `Terminated`、有时记 `Completed`。裁决点是记录上的
//! `terminating` 标记：终止链路在 `abort` 之前置位，本表在写任何终态之前与它同一个写锁内复读
//! （[`SubagentResults::settle_background`]）。认领先到 → 记录写 `Terminated`，任务登记簿的终态
//! 交给终止链路的 `stop`，**本层不再 `finish`**；报告先到 → 记录与任务都按报告结算，之后的终止
//! 只做幂等返回。
//!
//! 派发记录的结算只表达“这次运行跑完了没有”：`Completed`、`Failed` 或（被认领时）`Terminated`，
//! 不会凭空写一个与终止链路矛盾的状态。
//!
//! # 等待出错按失败结算，且只结算一次
//!
//! `wait_submission` 返回错误时没有报告可看。**未**被终止认领时，本表按 `Failed` 结算任务
//! （摘要固定 `the background run could not be awaited`）并把派发记录写成 `Failed`；若终止方
//! 已经认领，则记录维持 `Terminated`、任务由终止链路的 `stop` 收场，本层不 `finish`。两种分支
//! 各记一条如实说明的 WARN。此后不再重试——监控任务只跑一次，也就只有一次结算。
//!
//! # “记录不存在”与“记录读不出来”是两件事
//!
//! 结算读记录时只把 [`SubagentError::AgentNotFound`] 当成“没有可写的对象”，此时任务端口
//! 仍按报告结算（任务不能悬着）。其余错误——台账文件损坏、读取被取消——**不**结算任务：读不出
//! 记录不等于这次运行收场了，把一次仍在推进的运行登记成完成，重启后它还会被投影成“进程崩溃”，
//! 凭空造出一个恢复候选。这种结论只记一条 WARN，任务留给宿主关闭与任务注册表自己的清理路径。
//!
//! # 取消与代次退出
//!
//! 本表观察代次令牌（装配在代次退出时 `cancel`），并自持一个表级令牌供
//! [`Activations::cancel_all`]。取消是协作式的：监控任务在 `select!` 里与两个令牌赛跑，取消即丢弃
//! `wait_submission` future（这一次运行不再结算）；[`Activations::drain`] 在锁内关闭本表、取消令牌
//! 并取走任务集合，然后在锁外 join 全部任务。**没有超时、没有游离任务**：一个挂起的等待只有被
//! 取消才会返回，因此代次退出一定会结束。关闭之后 [`Activations::track`] 一律拒绝
//! （`the activations table is closed`），避免关闭之后又起一个没人 join 的监控任务。
//!
//! 被取消的运行没有收场报告，本表**不**伪造一个 `Failed`：任务登记簿的收场属于宿主关闭与任务
//! 注册表自己的清理路径。取消只留下一条 WARN，说明“这次监控先于结算结束”。
//!
//! # 报告优先于取消
//!
//! `select!` 的第一个分支是等待终态：取消与报告同时就绪时，先落地的报告仍然会被结算。代次退出
//! 期间的这次结算不会让任务悬着，也不会把已经交付的终态丢掉；取消只结束**还没有**结果的等待。

use std::sync::{Arc, Mutex};

use agent_runtime_contracts::execution_and_scheduling::{
    AgentError, SubmissionId, SubmissionOutcome, SubmissionReport, UsageSummary,
};
use agent_runtime_contracts::services::execution_and_scheduling::AgentRuntimeService;
use core_contracts::{AgentId, CancellationToken, SessionId};
use subagent_contracts::SubagentError;
use subagent_contracts::ports::{
    TaskHandle, TaskRuntimePort, TaskTerminalResult, TaskTerminalStatus,
};
use subagent_contracts::subagent::SubagentStatus;
use subagent_contracts::{SubagentWorkspacePort, WorkspaceLease};
use tokio::task::JoinSet;

use crate::lock;
use crate::subagent::execution::failure::report_cause;
use crate::subagent::execution::isolation;
use crate::subagent::execution::task::progress::SubagentProgress;
use crate::subagent::result::SubagentResults;
use crate::subagent::result::outcome::project_outcome;

/// 本表关闭后 [`Activations::track`] 的固定说明。
const TABLE_CLOSED: &str = "the activations table is closed";

/// 等待终态失败时写进任务登记簿的固定摘要：调用方据此区分“没跑起来”和“跑完失败”。
const WAIT_FAILED_SUMMARY: &str = "the background run could not be awaited";

/// 在途 activation 表：持有在途监控任务与关闭标记，代次退出时可取消并 join。
///
/// 只持有两样东西：两个取消令牌，以及受锁保护的任务集合（含关闭标记）——关闭与登记在同一把锁里，
/// 因此“drain 之后又起一个监控”不可能发生。结算所需的下游端口不在这里，它们随每次运行一起交给
/// [`Activations::track`]，见模块文档“谁拥有什么”。
///
/// 不实现 `Clone`：本表是监控任务的唯一所有者，复制一份会让“谁来 drain”变得含糊；装配用
/// `Arc<Activations>` 共享同一份。
pub struct Activations {
    /// 代次取消信号：装配在代次退出时 `cancel`；本表只观察它，从不取消它。
    generation: CancellationToken,
    /// 本表自持的取消信号：[`Activations::cancel_all`] 取消的就是它，因此不会连带作废代次信号。
    rounds: CancellationToken,
    /// 在途监控任务与关闭标记；两者由同一把锁保护，见类型文档。
    in_flight: Mutex<InFlight>,
}

impl Activations {
    /// 用代次取消信号构造一份空表。
    ///
    /// 传入的令牌**不会被本表取消**：装配取消它表示“这一代结束了”，本表随之丢弃全部在途监控。
    /// 结算所需的端口由每次运行的 [`TrackedRun`] 携带，而不是在构造时注入——它们属于单次运行，
    /// 放进表里会让“表是纯生命周期容器”这件事失效。
    pub fn new(signal: CancellationToken) -> Self {
        Self {
            generation: signal,
            rounds: CancellationToken::new(),
            in_flight: Mutex::new(InFlight {
                tasks: JoinSet::new(),
                closed: false,
            }),
        }
    }

    /// 登记一次可跟踪的运行（后台与继承型）并启动监控任务。
    ///
    /// `run` 一次给全这次运行需要的东西：等待终态用的运行时，结算用的结果层、任务端口与工作副本
    /// 端口，以及任务句柄、提交标识、代理与会话标识。登记必须在任务登记与提交运行之后、`execute`
    /// 返回之前完成，否则受理后的收场没有人等。
    ///
    /// 返回即表示任务已提交到监控集合；此后的推进与收场都发生在监控任务里，调用方拿到的只是
    /// 受理的事实。
    ///
    /// # 错误
    ///
    /// [`Activations::drain`] 之后调用返回 [`SubagentError::Internal`]，`detail` 为
    /// `the activations table is closed`。执行层据此只记一条 WARN：运行已经受理，写不进表
    /// 不该把派发改成失败。
    pub fn track(&self, run: TrackedRun) -> Result<(), SubagentError> {
        let mut in_flight = lock(&self.in_flight);
        if in_flight.closed {
            return Err(closed());
        }
        // 顺手回收已经结束的监控任务：本表活到代次结束，结果留着不取会一直占内存。
        while let Some(joined) = in_flight.tasks.try_join_next() {
            warn_unclean(&joined);
        }
        in_flight.tasks.spawn(settle_run(
            run,
            self.generation.clone(),
            self.rounds.clone(),
        ));
        Ok(())
    }

    /// 登记一次静默 fork 并启动无任务监控。
    ///
    /// 静默形态不登记任务，因此监控只等 `wait_submission` 的终态，把状态与摘要写回内存派发记录；
    /// 不碰任务端口，也不触发任何通知事件。取消语义与 [`Activations::track`] 相同。
    ///
    /// # 错误
    ///
    /// [`Activations::drain`] 之后调用返回 [`SubagentError::Internal`]，`detail` 为
    /// `the activations table is closed`；执行层只记一条 WARN，受理结果不变。
    pub fn track_silent(&self, run: SilentRun) -> Result<(), SubagentError> {
        let mut in_flight = lock(&self.in_flight);
        if in_flight.closed {
            return Err(closed());
        }
        while let Some(joined) = in_flight.tasks.try_join_next() {
            warn_unclean(&joined);
        }
        in_flight.tasks.spawn(settle_silent(
            run,
            self.generation.clone(),
            self.rounds.clone(),
        ));
        Ok(())
    }

    /// 取消全部在途监控（本轮取消），不关闭本表。
    ///
    /// 只取消本表自持的令牌：代次信号不受影响，已经结束的任务也不受影响（它们的回收仍要等
    /// [`Activations::drain`] 或下一次 `track`）。
    pub fn cancel_all(&self) {
        self.rounds.cancel();
    }

    /// 关闭本表、取消全部监控并等待它们结束（幂等）。
    ///
    /// 顺序固定：置关闭 → 取消 → join。先取消再 join 是必须的：一个挂起的 `wait_submission` 不会
    /// 自己返回，只有取消才能让监控任务及时收场。关闭与取走任务在同一把锁内完成，因此之后到来的
    /// [`Activations::track`] 不会再起一个没人 join 的任务。
    ///
    /// join **没有超时**：被取消的等待一定会返回，代次退出因此一定会结束，但会一直等到各监控任务
    /// 真的退出为止。单个监控任务没有干净结束（恐慌）只记一条 WARN——它的恐慌已经由运行时上报，
    /// 再变成调用方的失败没有额外信息。
    pub async fn drain(&self) {
        let tasks = {
            let mut in_flight = lock(&self.in_flight);
            in_flight.closed = true;
            self.cancel_all();
            std::mem::take(&mut in_flight.tasks)
        };
        join_in_flight(tasks).await;
    }
}

/// 一条可跟踪运行的全部入参：等什么、结算到哪儿、副本归谁。
///
/// 由执行层在受理之后一次构造，此后只有监控任务读它；本表不保留副本。
pub struct TrackedRun {
    /// 代理运行时服务：`wait_submission` 等终态。
    pub runtime: Arc<AgentRuntimeService>,
    /// 结果层：写派发记录的终态、摘要与失败分类。
    pub results: Arc<dyn SubagentResults>,
    /// 任务运行时端口：按结论结算任务登记簿。
    pub task_runtime: Arc<dyn TaskRuntimePort>,
    /// 进度上报表：收场时删除这次运行的表项。
    pub progress: Arc<SubagentProgress>,
    /// 隔离工作副本端口：运行收场后收尾。
    pub workspace: Arc<dyn SubagentWorkspacePort>,
    /// 任务句柄：`finish` 的入参。
    pub handle: TaskHandle,
    /// 运行时的提交标识：`wait_submission` 的入参。
    pub submission: SubmissionId,
    /// 派发记录的键：终态通知按它定位。
    pub agent_id: AgentId,
    /// 运行所在的会话：等待终态按它定位实例。
    pub session_id: SessionId,
    /// 派发记录所属的父会话：收场时按它定位盘上的那份记录（记录已离开内存时用）。
    pub parent_session: SessionId,
    /// 这次运行的隔离工作副本；未请求隔离时为 `None`，收场后收尾。
    pub lease: Option<WorkspaceLease>,
}

/// 一条静默 fork 的入参：没有任务句柄，只有等待与结算需要的东西。
///
/// 静默形态不登记任务，因此也不需要任务端口；其余端口与 [`TrackedRun`] 同一口径。
pub struct SilentRun {
    /// 代理运行时服务：`wait_submission` 等终态。
    pub runtime: Arc<AgentRuntimeService>,
    /// 结果层：把终态写回内存派发记录。
    pub results: Arc<dyn SubagentResults>,
    /// 隔离工作副本端口：运行收场后收尾。
    pub workspace: Arc<dyn SubagentWorkspacePort>,
    /// 在途运行表：收场时删除这次运行的表项（静默型没有任务可上报，但权限改写按它判断答复能力）。
    pub progress: Arc<SubagentProgress>,
    /// 运行时的提交标识：`wait_submission` 的入参。
    pub submission: SubmissionId,
    /// 派发记录的键：终态按它写回内存。
    pub agent_id: AgentId,
    /// 运行所在的会话：等待终态按它定位实例。
    pub session_id: SessionId,
    /// 派发记录所属的父会话：内存淘汰按父会话统计。
    pub parent_session: SessionId,
    /// 这次运行的隔离工作副本；未请求隔离时为 `None`，收场后收尾。
    pub lease: Option<WorkspaceLease>,
}

/// 静默 fork 的监控：等终态后只写内存记录，不碰任务端口、不发任何通知。
///
/// 与 [`settle_run`] 的差别只在收场：静默形态没有任务可 `finish/stop`，结算只走
/// [`SubagentResults::settle_background_classified`] 的内存分支（结果层按记录是否静默决定
/// 是否落盘与写元数据）。取消分支直接丢弃等待——没有报告就没有终态可写；被取消的运行不收尾
/// 工作副本，运行可能仍在推进。报告属于当前运行（含记录已缺失）时收尾工作副本。
///
/// 无论走哪个分支，返回之前都要删除在途运行表里这次运行的表项：`wait_submission` 一旦返回，
/// 这次运行就不会再产生轮次，权限改写也不该再按"无人值守"拒绝它的后续调用。
async fn settle_silent(run: SilentRun, generation: CancellationToken, rounds: CancellationToken) {
    let session_id = run.session_id.clone();
    let submission = run.submission.clone();
    let runtime = Arc::clone(&run.runtime);
    tokio::select! {
        biased;
        report = runtime.api.wait_submission(&session_id, &submission) => {
            let settled = match report {
                Ok(report) => Settled::from_report(report),
                Err(error) => {
                    tracing::warn!(
                        target: crate::LOG_TARGET,
                        agent_id = %run.agent_id,
                        code = error.code(),
                        "the silent fork could not be awaited; the record is settled as failed"
                    );
                    Settled::not_awaited()
                }
            };
            match run
                .results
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
                Ok(crate::subagent::BackgroundSettlement::Stale) => tracing::warn!(
                    target: crate::LOG_TARGET,
                    agent_id = %run.agent_id,
                    "a stale silent fork report arrived for a run that was resumed; the record keeps the current run"
                ),
                // 报告属于当前运行（或记录已经收场）：运行结束，收尾工作副本。
                Ok(_) => isolation::release(&run.workspace, run.lease.clone()).await,
                // 记录缺失也说明这次运行不再由本表承载：副本没有继续存在的理由。
                Err(SubagentError::AgentNotFound { .. }) => {
                    tracing::warn!(
                        target: crate::LOG_TARGET,
                        agent_id = %run.agent_id,
                        "the silent fork record is missing from the ledger; the run is settled"
                    );
                    isolation::release(&run.workspace, run.lease.clone()).await;
                }
                Err(error) => tracing::warn!(
                    target: crate::LOG_TARGET,
                    agent_id = %run.agent_id,
                    code = error.code(),
                    "the silent fork record could not be settled in memory"
                ),
            }
        }
        () = generation.cancelled() => {}
        () = rounds.cancelled() => {}
    }
    // 等待一旦返回，这次运行就不会再产生轮次，权限改写也不该再按"无人值守"拒绝它的后续调用：
    // 表项由执行层在提交运行之前写入，删除点在这里与 [`settle_run`] 同一口径。
    run.progress.forget(&run.session_id);
}

/// 受锁保护的在途集合：监控任务与关闭标记必须一起读写（见 [`Activations`] 的类型文档）。
struct InFlight {
    /// 在途监控任务；每个任务对应一次已受理的运行。
    tasks: JoinSet<()>,
    /// 是否已关闭；[`Activations::drain`] 之后拒绝新任务。
    closed: bool,
}

/// 等待一组已被 [`Activations::drain`] 取走的监控任务结束。
async fn join_in_flight(mut tasks: JoinSet<()>) {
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
/// 这次运行就不会再产生轮次（见模块文档“谁拥有什么”）；表项由执行层在提交运行之前写入。
async fn settle_run(run: TrackedRun, generation: CancellationToken, rounds: CancellationToken) {
    // 先把等待需要的两个标识克隆出来：`select!` 里的 future 只在等待期间借用它们，不借用 `run`。
    let session_id = run.session_id.clone();
    let submission = run.submission.clone();
    let runtime = Arc::clone(&run.runtime);
    tokio::select! {
        biased;
        report = runtime.api.wait_submission(&session_id, &submission) => {
            match report {
                Ok(report) => settle_report(&run, report).await,
                Err(error) => settle_wait_error(&run, error).await,
            }
        }
        () = generation.cancelled() => warn_generation_cancelled(&run.agent_id),
        () = rounds.cancelled() => warn_table_cancelled(&run.agent_id),
    }
    run.progress.forget(&run.session_id);
}

/// 按运行报告结算：任务的终态、摘要与用量都来自报告。
async fn settle_report(run: &TrackedRun, report: SubmissionReport) {
    settle(run, Settled::from_report(report)).await;
}

/// 等待出错：按报告失败结算一次，并按实际走到的分支记一条 WARN。
///
/// 没有报告可看，摘要固定；但“按失败结算”只对未被认领的记录成立。终止方已经认领时记录写
/// `Terminated`、任务由终止链路的 `stop` 收场，本层不会 `finish`——文案必须如实说这一支，
/// 不能再声称“任务按失败结算了”。
async fn settle_wait_error(run: &TrackedRun, error: AgentError) {
    let code = error.code();
    let path = settle(run, Settled::not_awaited()).await;
    match path {
        SettlePath::Reported | SettlePath::MissingRecord => {
            agent_telemetry::event!(
                Warn,
                "the background run could not be awaited; the task is settled as failed",
            );
            tracing::warn!(
                target: crate::LOG_TARGET,
                agent_id = %run.agent_id,
                code,
                "the background run could not be awaited; the task is settled as failed"
            )
        }
        SettlePath::Terminated => {
            agent_telemetry::event!(
                Warn,
                "the background run could not be awaited; the claimed termination stands and the task is left to the stop path",
            );
            tracing::warn!(
                target: crate::LOG_TARGET,
                agent_id = %run.agent_id,
                code,
                "the background run could not be awaited; the claimed termination stands and the task is left to the stop path"
            )
        }
        SettlePath::AlreadyTerminal => {
            agent_telemetry::event!(
                Warn,
                "the background run could not be awaited; the dispatch record was already settled",
            );
            tracing::warn!(
                target: crate::LOG_TARGET,
                agent_id = %run.agent_id,
                code,
                "the background run could not be awaited; the dispatch record was already settled"
            )
        }
        SettlePath::Stale => {
            agent_telemetry::event!(
                Warn,
                "the background run could not be awaited; the report belongs to a previous run that was resumed",
            );
            tracing::warn!(
                target: crate::LOG_TARGET,
                agent_id = %run.agent_id,
                code,
                "the background run could not be awaited; the report belongs to a previous run that was resumed"
            )
        }
        SettlePath::Unreadable => {
            agent_telemetry::event!(
                Warn,
                "the background run could not be awaited and its dispatch record could not be read; the task is left unsettled",
            );
            tracing::warn!(
                target: crate::LOG_TARGET,
                agent_id = %run.agent_id,
                code,
                "the background run could not be awaited and its dispatch record could not be read; the task is left unsettled"
            )
        }
    }
}

/// [`settle`] 实际走了哪条分支：等待错误的诊断文案要说明“任务到底有没有被结算”。
///
/// 续命路径（[`crate::subagent::recovery`]）复用同一个结算入口时也会拿到这个结论，但它只用来
/// 决定诊断；终态事实以台账读回为准。
pub(crate) enum SettlePath {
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
/// 这是唤醒轮次与首轮派发共用的**唯一结算入口**：在途监控任务（[`settle_run`]）与续命路径
/// （[`crate::subagent::recovery`] 等待终态后的内联结算）都调用本函数，两个入口因此不会在台账上
/// 落地出两个不同的终态。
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
pub(crate) async fn settle(run: &TrackedRun, settled: Settled) -> SettlePath {
    match run
        .results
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
        Ok(crate::subagent::BackgroundSettlement::Reported) => {
            finish_task(run, &settled);
            // 运行已经收场：隔离工作副本按有无未提交变更收尾。
            isolation::release(&run.workspace, run.lease.clone()).await;
            SettlePath::Reported
        }
        // 终止方已认领（本次已写 `Terminated`）或记录早已收场：任务登记簿的终态来自终止链路的
        // `stop`，这里不再 `finish`——`TaskTerminalStatus` 也没有“被终止”取值。运行已经结束，
        // 工作副本同样收尾。
        Ok(crate::subagent::BackgroundSettlement::Terminated) => {
            isolation::release(&run.workspace, run.lease.clone()).await;
            SettlePath::Terminated
        }
        Ok(crate::subagent::BackgroundSettlement::AlreadyTerminal) => {
            isolation::release(&run.workspace, run.lease.clone()).await;
            SettlePath::AlreadyTerminal
        }
        // 报告不属于记录的当前运行：续命已经把同一条记录重新打开，这份报告是上一次的迟到结论；
        // 工作副本归新运行使用，不能在这里收尾。
        Ok(crate::subagent::BackgroundSettlement::Stale) => {
            agent_telemetry::event!(
                Warn,
                "a stale background report arrived for a run that was resumed; the record keeps the current run",
            );
            tracing::warn!(
                target: crate::LOG_TARGET,
                agent_id = %run.agent_id,
                "a stale background report arrived for a run that was resumed; the record keeps the current run"
            );
            SettlePath::Stale
        }
        // 记录确实不在台账里：记录侧已无对象可写，但任务不能因此悬着，仍按报告结算任务端口。
        Err(SubagentError::AgentNotFound { .. }) => {
            agent_telemetry::event!(
                Warn,
                "the dispatch record of the settled background run is missing from the ledger",
            );
            tracing::warn!(
                target: crate::LOG_TARGET,
                agent_id = %run.agent_id,
                "the dispatch record of the settled background run is missing from the ledger"
            );
            finish_task(run, &settled);
            // 运行已经结束、记录也不在了：工作副本没有继续存在的理由，同样收尾。
            isolation::release(&run.workspace, run.lease.clone()).await;
            SettlePath::MissingRecord
        }
        // 读不出来不等于收场：不写记录、也不结算任务，把结论留给别的路径（重启投影、宿主关闭）。
        // 工作副本同理不收尾：运行可能仍在推进。
        Err(error) => {
            agent_telemetry::event!(
                Warn,
                "the dispatch record of the settled background run could not be read; the task is left unsettled",
            );
            tracing::warn!(
                target: crate::LOG_TARGET,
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
fn finish_task(run: &TrackedRun, settled: &Settled) {
    let status = if settled.status == SubagentStatus::Completed {
        TaskTerminalStatus::Completed
    } else {
        TaskTerminalStatus::Failed
    };
    let result = TaskTerminalResult {
        status,
        summary: settled.task_summary(),
        usage: settled.usage.clone(),
    };
    if run.task_runtime.finish(&run.handle, result).is_err() {
        agent_telemetry::event!(
            Warn,
            "the settled background task could not be written to the task registry",
        );
        tracing::warn!(
            target: crate::LOG_TARGET,
            agent_id = %run.agent_id,
            "the settled background task could not be written to the task registry"
        );
    }
}

/// 一次结算的结论：派发记录的状态、摘要、失败分类与本次运行的用量。
///
/// 状态、摘要与分类来自 [`project_outcome`]（唯一的投影点）；用量只在这里补上，因为它属于任务
/// 登记簿而不是派发台账。续命路径（[`crate::subagent::recovery`]）结算唤醒轮次时复用同一份
/// 结论，构造入口是 [`Settled::from_report`] 与 [`Settled::not_awaited`]。
pub(crate) struct Settled {
    /// 写进派发台账的状态（`Completed` / `Failed` / `Terminated`）。
    pub(crate) status: SubagentStatus,
    /// 结果摘要；失败、无输出与取消时为 `None`。
    pub(crate) summary: Option<String>,
    /// 稳定失败分类；成功为 `None`。取值见 [`crate::subagent::result::outcome`] 的口径表。
    pub(crate) error_type: Option<&'static str>,
    /// 可外传的失败原因码（见 [`crate::subagent::execution::failure`]）；成功、取消与“正在
    /// 关闭”为 `None`。它只进任务摘要，不写派发台账：台账的失败分类由 `error_type` 表达。
    pub(crate) cause: Option<String>,
    /// 本次运行的用量；没有已执行报告时为 `None`。
    pub(crate) usage: Option<UsageSummary>,
}

impl Settled {
    /// 从提交报告得出结论：状态、摘要与分类交给投影层，只有用量由本层补上。
    ///
    /// 用量只在**成功**收场时登记：任务登记簿记的是“这次交付消耗了多少”，而失败、中断与取消的
    /// 运行没有交付结果；它们的消耗属于运行时的用量事实，不在这里重复。
    pub(crate) fn from_report(report: SubmissionReport) -> Self {
        let projection = project_outcome(&report.outcome);
        // 原因码在结局被借用之后提取：投影只看状态，原因取同一条报告里的稳定标识。
        let cause = report_cause(&report.outcome, &report.errors);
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
            cause,
            usage,
        }
    }

    /// 等待终态时出错：没有报告可看，按失败结算，摘要固定。
    ///
    /// 不写失败分类：分类描述“运行为什么收场”，而这里连收场报告都没有，编一个分类只会让这条
    /// 记录看起来像一次已知原因的失败。
    pub(crate) fn not_awaited() -> Self {
        Self {
            status: SubagentStatus::Failed,
            summary: Some(WAIT_FAILED_SUMMARY.to_owned()),
            error_type: None,
            cause: None,
            usage: None,
        }
    }

    /// 写进任务登记簿的摘要：成功取结果摘要，失败取“分类: 原因码”。
    ///
    /// 任务登记簿的 `summary` 只有成功的运行带结果正文（失败与取消都是 `None`）。失败时父级
    /// 原本只能看到标签加状态，分不清“没跑起来”与“跑完失败”、更不知道卡在哪一步；因此这里
    /// 用失败分类加原因码补一行说明。分类与原因码都是稳定标识，可以直接进任务通知。
    pub(crate) fn task_summary(&self) -> Option<String> {
        self.summary.clone().or_else(|| {
            let cause = self.cause.as_ref()?;
            let kind = self.error_type?;
            Some(format!("{kind}: {cause}"))
        })
    }
}

/// 记一条“监控被代次退出取消”的诊断：只带代理标识，不带会话标识与提交标识。
fn warn_generation_cancelled(agent_id: &AgentId) {
    agent_telemetry::event!(
        Warn,
        "a background run monitor was cancelled by the generation exit before the run settled",
    );
    tracing::warn!(
        target: crate::LOG_TARGET,
        agent_id = %agent_id,
        "a background run monitor was cancelled by the generation exit before the run settled"
    );
}

/// 记一条“监控被本表关闭取消”的诊断：与代次退出分开记，因为来路不同。
fn warn_table_cancelled(agent_id: &AgentId) {
    agent_telemetry::event!(
        Warn,
        "a background run monitor was cancelled by the table drain before the run settled",
    );
    tracing::warn!(
        target: crate::LOG_TARGET,
        agent_id = %agent_id,
        "a background run monitor was cancelled by the table drain before the run settled"
    );
}

/// 一个监控任务没有干净结束（恐慌或被取消）时的固定告警。
///
/// 恐慌已经由运行时上报，这里只补“监控任务不在了”这个事实；取消是正常路径，因此措辞保持中性。
fn warn_unclean(joined: &Result<(), tokio::task::JoinError>) {
    if let Err(error) = joined {
        agent_telemetry::event!(Warn, "a background run monitor did not finish cleanly");
        tracing::warn!(
            target: crate::LOG_TARGET,
            cancelled = error.is_cancelled(),
            panicked = error.is_panic(),
            "a background run monitor did not finish cleanly"
        );
    }
}

/// 本表关闭后的固定错误：文案是稳定的一句话，调用方按 [`SubagentError::code`] 判断。
fn closed() -> SubagentError {
    SubagentError::Internal {
        detail: TABLE_CLOSED.to_owned(),
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/subagent/execution/activation/tests.rs"]
mod tests;
