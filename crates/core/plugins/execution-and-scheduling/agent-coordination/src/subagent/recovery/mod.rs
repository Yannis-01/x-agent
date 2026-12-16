//! 恢复层：续命已停止的子代理、算出恢复候选、批量续跑。
//!
//! 恢复是“接着跑”而不是“重新派发”：子代理标识、子会话与首次派发的执行选项都不变，只追加
//! 一条续接输入。因此本层**不建会话**——建会话会撞上同标识的既有会话（`AlreadyExists`），
//! 而恢复的全部意义就是沿用那个会话；本层只 `open_session` 校验它还在。
//!
//! # 与结果层的分工
//!
//! 本层不自己维护状态副本：候选从台账（[`crate::subagent::result`] 写入的那份记录，内存未命中时
//! 回读父会话的 `subagents/` 目录，即
//! `{session_data_dir(parent_session)}/subagents/agent-<id>.ledger.json`）里筛，续命后的终态也写回
//! 同一份台账：
//!
//! 1. 打开子会话与提交运行**之前**先 `begin_resume` 占住记录（把已收场的记录重新打开为
//!    `Running`）。判断与置位在同一个写锁内完成，并发到达的第二次续命因此会当场失败，同一
//!    身份上不会出现两条运行；同时记录离开旧终态，新运行的终态才不会被“首终态生效”丢掉。
//! 2. 唤醒轮次与首轮派发走**同一条**登记、跟踪、结算链路（入口不同，链路唯一）：占位之后按
//!    `task_id = 子代理标识`、后台形态登记任务——登记簿把已终态的同 id 记录重开为新记录
//!    （`is_resume` 由它自己点亮），句柄写回台账（`ResultLayer::attach_task`），进度上报表在
//!    提交之前登记。同步形态的记录此前没有任务编号，这一步让它同样获得可查询的任务视图。
//! 3. 提交受理后把**新的** submission 标识写回记录（`ResultLayer::attach_submission`）：旧标识属于
//!    上一次尝试，续命必须换成这一次的；写台账失败只记一条 WARN，不让续命报错。
//! 4. 收场结算只有一条链路：投递把这一轮交给
//!    [`crate::subagent::execution::activation::Activations`] 的监控任务；续命要同步等终态，直接
//!    调用监控结算的同一个入口。台账终态、元数据、任务端口与完成通知都从那里落地，本层不再
//!    自己拼第二条写路径。
//! 5. 返回值里的状态是**从台账读回来的终态**，不是本地推断的“大致状态”：调用方看到的与随后
//!    查询到的是同一个值。
//!
//! 提交或等待失败时，本层先把记录结算回一个终态（`Failed` + `start_failed`）再返回错误：留在
//! `Running` 上的记录会让这个子代理永远“看起来在跑”，后续查询与并发判断都会跟着错；已登记的
//! 任务同样按“起步失败”结算，不留悬挂的 `Running` 任务。
//!
//! # 候选的失败类型映射
//!
//! 台账里的 `error_type` 由执行侧/协调器按上游错误码写入，本层只识别它。取值与设计
//! §3.1.6.5 的 C8 映射一致：
//!
//! | `error_type` | 上游来源 |
//! |---|---|
//! | `rate_limit` | 模型侧限流（`ErrorCategory::RateLimited`） |
//! | `api_error` | 其余模型侧错误（超时、不可用、校验失败等） |
//! | `no_response_requested` | 未发生模型请求（`CancelledBeforeStart`、LoopStart 失败） |
//! | `process_crashed` | 上一进程遗留的 `Pending`/`Running`，重启时投影为 `Terminated` |
//!
//! 不在表里的值**不构成候选**：恢复要重跑，认不出失败分类的子代理重跑只会再失败一次，
//! 而“静默重试一个磁盘写满的子代理”比不重试更糟。`process_crashed` 不需要上游分类，重启投影
//! 直接写入；其余三个上游分类的结构化来源（C8）尚未落地，见 `14-status-and-todo.md`。
//!
//! # 续命自己写入的失败分类
//!
//! 续命的新运行收场时，本层按 `project_outcome` 给出的稳定分类写台账，它们描述的是“这次续命
//! 为什么没跑完”，与上面的上游分类分属两个来源：
//!
//! | 分类 | 含义 |
//! |---|---|
//! | `closing` | 运行时正在关闭，输入没有被处理 |
//! | `run_failed` | 这次运行执行了但以失败/中断收场，或前一 Run 失败导致输入未被处理 |
//! | `start_failed` | 运行没有开始（LoopStart 失败，或提交/打开会话就失败） |
//! | `faulted` | 代理实例故障，输入没有被处理 |
//! | `cancelled` | 运行在开始之前被取消 |
//!
//! 这五个值**永远不构成恢复候选**（决策：续命已经试过一次，再自动重试同一条路径没有意义；
//! 上游分类才表示“换个时间重跑可能就好了”）。续命成功后分类被清空——一次成功的运行不该
//! 带着失败类型。
//!
//! 同一张投影表由 [`crate::subagent::execution::activation`] 共用
//! （[`crate::subagent::result::outcome`] 是唯一投影点）：同一个上游结果不会因为“谁在等它”而在
//! 台账上落地成两个不同的终态。
//!
//! # 文件
//!
//! 本模块放端口、层与续命/投递；[`candidates`] 放候选筛选与批量恢复——两者的筛选口径必须一致，
//! 所以放在同一个文件里，而不是让“进了 `attempts` 却没进候选”成为可能。
//!
//! # 活跃记录不是候选
//!
//! 能把 `Pending`/`Running` 投影成 `Terminated` + `process_crashed` 的只有**上一进程遗留**的
//! 记录。本进程内存里仍有记录的标识是正在跑的子代理：它没有崩溃，投影它只会让“刚续命、还在跑”
//! 的子代理立刻又以 `process_crashed` 回到待恢复列表里。因此候选扫描按标识取内存副本，只有
//! 内存里也没有的记录才做重启投影。
//!
//! # 推荐等级
//!
//! 候选统一返回 [`RecoveryCandidateStatus::RecommendedRetry`]：恢复永远由调用方通过
//! [`SubagentRecovery::batch_recover`] 选择，不存在自动重试；原先“该失败之后同父会话已有成功
//! 终态就降为 `manual_retry`”的比较依赖 Completed 记录，而 Completed 在每会话 20 条上限下会被
//! 优先淘汰，重启后不可靠，因此删除。
//!
//! # 批量恢复
//!
//! [`SubagentRecovery::batch_recover`] 按入参顺序逐个续跑：不在候选里的标识进
//! `rejected_agent_ids`（**不报错、不静默丢弃**，调用方据此知道哪些请求没被受理），受理的
//! 每一个各占 `attempts` 的一项。单个失败只记在它自己的那项上，不影响其余候选——批量恢复的
//! 价值就在于“能救几个是几个”。
//!
//! # 失败约定
//!
//! 台账没有记录 → [`AgentCoordinationError::SessionRecordMissing`]（从未登记 / 已被每会话 20 条
//! 上限淘汰 / 子会话转录不存在，而不是“代理不存在”）；记录不是 `Failed`/`Terminated` →
//! [`AgentCoordinationError::Internal`]；子会话打不开时 `SessionError::NotFound` →
//! [`AgentCoordinationError::SessionRecordMissing`]，其余上游错误按 `crate::error` 的唯一翻译点映射。

pub mod candidates;

use std::sync::Arc;
use std::time::Duration;

use agent_coordination_contracts::AgentCoordinationError;
use agent_coordination_contracts::SubagentWorkspacePort;
use agent_coordination_contracts::ports::{CancelHook, TaskError, TaskHandle, TaskRuntimePort};
use agent_coordination_contracts::subagent::{
    BoxFuture, RecoveryCandidate, RecoveryPipelineResult, ResumeResult, SubagentMessageResult,
    SubagentMetadataStore, SubagentStatus,
};
use agent_runtime_contracts::execution_and_scheduling::{Prompt, RunAgentReceipt, RunAgentRequest};
use agent_runtime_contracts::services::execution_and_scheduling::AgentRuntimeService;
use context_management_contracts::session::SessionError;
use context_management_contracts::session::service::SessionService;
use core_contracts::{AgentId, SessionId};

use crate::subagent::dispatch::gate::DispatchGate;
use crate::subagent::execution::activation::{Activations, Settled, SilentRun, TrackedRun, settle};
use crate::subagent::execution::forms::background::settle as settle_task;
use crate::subagent::execution::options::agent_options;
use crate::subagent::execution::task::cancel::cancel_hook;
use crate::subagent::execution::task::progress::SubagentProgress;
use crate::subagent::execution::task::registration::registration;
use crate::subagent::result::ledger::LedgerStoreLayer;
use crate::subagent::result::outcome::START_FAILED;
use crate::subagent::result::{
    ALREADY_RUNNING_DETAIL, ResultLayer, SubagentResults, record_is_terminal,
};
use crate::subagent::types::DispatchPlan;

/// 同 id 重开被拒时的重试上限：吸收“台账已终态、任务结算在途”的微窗口，持续被拒才报错。
///
/// 首轮监控把派发台账写成终态之后、任务端口结算之前的间隔只有一次 await，20ms × 10 足够覆盖
/// 常规调度延迟；翻倍也不会让真正的死锁更快暴露，反而拖慢失败路径。
const REGISTER_ATTEMPTS: usize = 10;

/// 同 id 重开被拒时的重试间隔。
const REGISTER_RETRY_INTERVAL: Duration = Duration::from_millis(20);

/// 任务登记持续被拒时的固定 `detail`：说明上一轮在任务登记簿里还没收场。
const PREVIOUS_ROUND_UNSETTLED_DETAIL: &str =
    "the previous round of the task has not settled in the registry";

/// 唤醒轮次的在途跟踪端口包：恢复层受理新一轮后，登记、跟踪与结算需要的全部下游。
///
/// 生产装配注入全套（与后台执行形态共用同一份 [`Activations`]、任务端口、进度上报表与工作
/// 副本端口）；单元测试可以不注入，唤醒退回“只受理、只结算台账”的旧行为，用例因此不必为
/// 不关心的断言装配全套替身。
pub struct DeliverTracking {
    /// 在途 activation 表：投递受理的新一轮由它等终态并结算。
    pub activations: Arc<Activations>,
    /// 任务运行时端口：唤醒轮次按后台形态登记任务，收场时由结算链路统一 `finish`。
    pub task_runtime: Arc<dyn TaskRuntimePort>,
    /// 进度上报表：任务登记之后、提交之前登记这次运行，让轮次事件写进任务登记簿。
    pub progress: Arc<SubagentProgress>,
    /// 隔离工作副本端口：唤醒轮次沿用既有子会话的工作目录，不建新副本；端口保持与后台
    /// 形态一致的收尾签名。
    pub workspace: Arc<dyn SubagentWorkspacePort>,
}

/// 恢复层端口：续命、投递、候选查询与批量恢复。
///
/// 对象安全（返回 [`BoxFuture`]）；实现是 [`RecoveryLayer`]。本 trait 不派发新子代理，也不
/// 终止：它只在既有子代理身份上续跑。
pub trait SubagentRecovery: Send + Sync {
    /// 续命一个已停止（`Failed`/`Terminated`）的子代理，追加一条输入并等待终态。
    ///
    /// 返回的 [`ResumeResult::status`] 是这次运行在台账里的终态：`Completed`（执行完成或被
    /// 预算/主动停止）、`Terminated`（开始前被取消或运行时正在关闭）、`Failed`（执行失败或
    /// 未开始）。它与随后查询到的台账状态是同一个值。
    ///
    /// 失败约定：台账没有记录 → [`AgentCoordinationError::SessionRecordMissing`]；记录不是
    /// 已停止状态（含并发续命已占位的 `Running`）→ [`AgentCoordinationError::Internal`]；子会话
    /// 打不开 → [`AgentCoordinationError::SessionRecordMissing`] 或上游映射；提交/等待失败按
    /// `crate::error` 映射。任何失败发生后，台账都被结算回一个终态，不会停在 `Running`。
    ///
    /// `parent_session` 既决定记录的位置（
    /// `{session_data_dir(parent_session)}/subagents/agent-<agent_id>.ledger.json`），也说明这次
    /// 续命属于哪个父会话：同一子代理标识在不同父会话下是两份互不相干的记录。
    fn resume_stopped<'a>(
        &'a self,
        parent_session: &'a SessionId,
        agent_id: &'a AgentId,
        message: &'a str,
    ) -> BoxFuture<'a, Result<ResumeResult, AgentCoordinationError>>;

    /// 给一个**已经收场**的子代理追加一条输入，受理即返回（不等待终态）。
    ///
    /// 与 [`SubagentRecovery::resume_stopped`] 的区别只有一处：续命是恢复链路的同步动作，要等
    /// 这一轮跑完才返回终态；投递是主代理继续驱动子代理的异步动作，受理即返回。两者受理后的
    /// 跟踪与结算同一条链路：投递把这一轮交给
    /// [`crate::subagent::execution::activation::Activations`] 的监控任务，收场时台账终态、任务
    /// 结算与 `task.notification` 都由它落地——父级既可以用 `TaskOutput` 读到本轮的新结果，也会
    /// 在收场时收到完成通知。
    ///
    /// 前置条件、失败约定与状态影响与 [`SubagentRecovery::resume_stopped`] 完全一致（记录必须
    /// 已经收场；任何失败都把记录结算回终态）。`Pending`/`Running` 的记录不属于这里——运行中的
    /// 输入排队由协调器直接交给运行时。
    fn deliver<'a>(
        &'a self,
        parent_session: &'a SessionId,
        agent_id: &'a AgentId,
        message: &'a str,
    ) -> BoxFuture<'a, Result<SubagentMessageResult, AgentCoordinationError>>;

    /// 列出一个父会话下可以恢复的候选，按台账顺序（子代理标识）返回。
    ///
    /// 只取 `Failed` 且失败类型在已知集合内的记录，以及上一进程遗留的 `Terminated` +
    /// `process_crashed`；本进程内存里仍活跃的记录不是候选（它还跑着，没有崩溃）。续命自己
    /// 写入的分类（`closing`/`run_failed`/`start_failed`/`faulted`/`cancelled`）同样不构成
    /// 候选，见模块文档。
    fn candidates<'a>(
        &'a self,
        parent_session: &'a SessionId,
    ) -> BoxFuture<'a, Result<Vec<RecoveryCandidate>, AgentCoordinationError>>;

    /// 批量恢复一批子代理：不在候选里的进 `rejected_agent_ids`，其余逐个续跑。
    ///
    /// 单个失败不中止整批，也不会把已经成功的尝试回滚。
    fn batch_recover<'a>(
        &'a self,
        parent_session: &'a SessionId,
        agent_ids: &'a [AgentId],
    ) -> BoxFuture<'a, Result<RecoveryPipelineResult, AgentCoordinationError>>;
}

/// 恢复层的实现：台账句柄与两个上游服务。
///
/// 上游服务以 `Arc` 共享（服务槽里的 `Box<dyn …Api>` 不是 `Clone`），与执行层的做法一致；
/// 本结构内部无可变状态，可复用于任意多次续命。
pub struct RecoveryLayer {
    /// 派发台账：内存里的活跃记录。
    gate: Arc<DispatchGate>,
    /// 持久化台账；候选与续命在内存未命中时从这里读。
    ledger: Option<Arc<LedgerStoreLayer>>,
    /// 代理运行时服务：受理续接输入并交付终态。
    runtime: Arc<AgentRuntimeService>,
    /// 会话服务：打开既有子会话（续命不新建会话）。
    session: Arc<SessionService>,
    /// 元数据存储：续命的终态经结果层回写到同一份 `agent-<id>.meta.json`。
    metadata_store: Arc<dyn SubagentMetadataStore>,
    /// 唤醒轮次的在途跟踪端口包；生产装配注入，测试可不注入（见 [`DeliverTracking`]）。
    tracking: Option<DeliverTracking>,
}

/// 唤醒前半段的产物：受理的运行与它的结算凭据。
///
/// 由 [`RecoveryLayer::open_round`] 一次构造，此后只有调用方读它；句柄为 `None` 表示这一轮
/// 不进任务链路（静默计划，或装配没有注入跟踪端口）。
struct OpenedRound {
    /// 唤醒轮次的任务句柄；静默计划与未注入跟踪端口时为 `None`。
    handle: Option<TaskHandle>,
    /// 运行受理回执：提交标识是结算与查询的对齐点。
    receipt: RunAgentReceipt,
    /// 运行所在的子会话（= 子代理标识）。
    session_id: SessionId,
}

impl RecoveryLayer {
    /// 用台账句柄、代理运行时服务、会话服务与元数据存储构造恢复层（进程内模式）。
    ///
    /// 装配方把与派发层/结果层**同一个** [`DispatchGate`] 的 `Arc`、与执行层同一份元数据存储
    /// 交给这里；测试按同样的形状包装替身。`tracking` 生产装配必须注入（唤醒轮次走任务链路），
    /// 单元测试可不注入。
    pub fn new(
        gate: Arc<DispatchGate>,
        runtime: Arc<AgentRuntimeService>,
        session: Arc<SessionService>,
        metadata_store: Arc<dyn SubagentMetadataStore>,
        tracking: Option<DeliverTracking>,
    ) -> Self {
        Self {
            gate,
            ledger: None,
            runtime,
            session,
            metadata_store,
            tracking,
        }
    }

    /// 构造带持久化台账的恢复层。
    pub(crate) fn with_ledger(
        gate: Arc<DispatchGate>,
        ledger: Arc<LedgerStoreLayer>,
        runtime: Arc<AgentRuntimeService>,
        session: Arc<SessionService>,
        metadata_store: Arc<dyn SubagentMetadataStore>,
        tracking: Option<DeliverTracking>,
    ) -> Self {
        Self {
            gate,
            ledger: Some(ledger),
            runtime,
            session,
            metadata_store,
            tracking,
        }
    }

    /// 结果层视图：续命的台账写入复用它的入口，而不是自己拼记录。
    fn results(&self) -> ResultLayer {
        match &self.ledger {
            Some(ledger) => ResultLayer::with_ledger(
                Arc::clone(&self.gate),
                Arc::clone(ledger),
                Arc::clone(&self.metadata_store),
            ),
            None => ResultLayer::new(Arc::clone(&self.gate), Arc::clone(&self.metadata_store)),
        }
    }

    /// 把一次失败的续命结算回终态：状态 `Failed` + 稳定的失败分类。
    ///
    /// 记录已经被 `begin_resume` 占成 `Running`，所以这里必须写回一个终态——否则这个子代理
    /// 会永远“看起来在跑”，后续查询、候选与并发判断全部跟着错。
    ///
    /// 结算本身失败只记一条固定告警：调用方要的是“这次续命为什么失败”，台账写不进去是另一件
    /// 事，不该把它替换掉原错误。
    async fn settle_failure(&self, agent_id: &AgentId, error_type: &str) {
        let results = self.results();
        // 先分类、后终态（设计 D6）：盘上不会出现“Failed 但没有分类”的中间态。
        if let Err(error) = results.classify(agent_id, Some(error_type)).await {
            tracing::warn!(
                target: crate::SUBAGENT_LOG_TARGET,
                agent_id = %agent_id,
                code = error.code(),
                "the failed resume could not be classified in the dispatch ledger"
            );
        }
        if let Err(error) = results
            .notify_terminal(agent_id, SubagentStatus::Failed, None)
            .await
        {
            tracing::warn!(
                target: crate::SUBAGENT_LOG_TARGET,
                agent_id = %agent_id,
                code = error.code(),
                "the failed resume could not be settled in the dispatch ledger"
            );
        }
    }

    /// 续命与投递共用的前半段：校验终态 → 占位 →（登记任务）→ 打开既有子会话 →
    /// （登记进度）→ 提交一轮输入。
    ///
    /// 返回这次运行的会话标识、受理回执与任务句柄；调用方决定要不要等终态——续命等到收场，
    /// 投递把这一轮交给在途 activation 表。
    ///
    /// 只有已经收场的子代理能续命：运行中的应该走“收消息继续”，Pending 的还没开始。这一层
    /// 检查给出精确原因；随后的 `begin_resume` 再做一次，并顺手占位。
    ///
    /// 收场的三种终态都放行：`Completed` 的记录是“继续一个跑完的子代理”（主代理投递消息走
    /// 这条），`Failed`/`Terminated` 是“重试一次失败或被中断的运行”。三者都是同一子代理身份
    /// 上的新一次运行，与恢复候选的过滤口径无关——候选只挑可自动重试的失败类型，投递不设这个
    /// 限制。
    ///
    /// 唤醒轮次与首轮派发走同一条登记、跟踪、结算链路（入口不同，链路唯一）：
    ///
    /// - 任务登记在占位之后、会话打开之前：`task_id` 仍是子代理标识，登记簿把已终态的同 id
    ///   记录重开为新记录；静默计划保持沉默契约不登记，装配未注入跟踪端口（测试）时同样不登记；
    /// - 同步形态的记录此前没有任务编号，这一步按**后台形态**登记后同样获得可查询的任务视图
    ///   （输出文件、状态与完成通知）；
    /// - 进度上报表在提交之前登记：运行一受理就可能开始跑，晚一步会漏掉轮次事件。
    ///
    /// 任何一步失败都把记录结算回 `Failed` + `start_failed` 并原样返回错误，不会把它悬在
    /// `Running` 上；已登记的任务同样按“起步失败”结算。
    async fn open_round(
        &self,
        parent_session: &SessionId,
        agent_id: &AgentId,
        message: &str,
    ) -> Result<OpenedRound, AgentCoordinationError> {
        let results = self.results();
        let record = match results.record(parent_session, agent_id).await {
            Ok(record) => record,
            // 内存与磁盘都没有这条记录：从未登记，或已被每会话 20 条上限淘汰。
            Err(AgentCoordinationError::AgentNotFound { .. }) => {
                return Err(AgentCoordinationError::SessionRecordMissing {
                    agent_id: agent_id.to_string(),
                });
            }
            Err(error) => return Err(error),
        };
        // 运行中与 `begin_resume` 报同一个固定 `detail`：并发的第二次续命无论在哪一步被拒，
        // 调用方拿到的都是“已经在跑”，而不是两个含义相近却互不相认的句子。
        if !record_is_terminal(&record) {
            return Err(if record.status == SubagentStatus::Running {
                AgentCoordinationError::Internal {
                    detail: ALREADY_RUNNING_DETAIL.to_owned(),
                }
            } else {
                AgentCoordinationError::Internal {
                    detail: format!(
                        "agent {agent_id} is {:?} and cannot be resumed",
                        record.status
                    ),
                }
            });
        }
        let plan = record.plan.clone();

        // 占位：并发到达的第二次续命会在这里失败，而不是在同一身份上再开一条运行。
        results.begin_resume(parent_session, agent_id).await?;

        // 任务登记（跟踪端口在场、宿主提供任务运行时、且计划不静默时）。宿主自述不可用是
        // **降级信号**而不是失败：与后台执行形态同一口径——没有任务运行时就没有任务视图，
        // 唤醒退化为“只结算台账”，恢复本身仍然可用。登记被拒（能力已探测为可用之后反悔）
        // 才是真实失败，按“起步失败”结算台账后原样报出。
        let handle = match (&self.tracking, plan.is_silent()) {
            (Some(tracking), false) if tracking.task_runtime.is_available() => {
                match self.register_round(&plan).await {
                    Ok(handle) => Some(handle),
                    Err(error) => {
                        self.settle_failure(agent_id, START_FAILED).await;
                        return Err(error);
                    }
                }
            }
            _ => None,
        };
        // 任务编号写回台账：同步形态的记录由此获得编号（终止链路可按它请求 `stop`），后台与
        // 继承型是同一值的重写。写台账失败只记 WARN——运行还没有提交，缺一个编号不该让续命
        // 报错。
        if let Some(handle) = &handle
            && let Err(error) = results.attach_task(agent_id, handle.task_id.clone()).await
        {
            tracing::warn!(
                target: crate::SUBAGENT_LOG_TARGET,
                agent_id = %agent_id,
                code = error.code(),
                "the resumed round task id could not be recorded in the dispatch ledger"
            );
        }

        // 打开既有子会话：`session_id = agent_id` 是派发层的约定。
        let session_id = SessionId::from(agent_id.as_str());
        if let Err(error) = self.session.api.open_session(&session_id, None, None).await {
            let error = match error {
                // 记录还在但子会话没了：对调用方而言同样是“记录不可用”，不是全新代理。
                SessionError::NotFound => AgentCoordinationError::SessionRecordMissing {
                    agent_id: agent_id.to_string(),
                },
                other => crate::error::session_error(agent_id, other),
            };
            // 运行没有开始：已登记的任务按起步失败结算，台账结算成 `Failed` + `start_failed`。
            self.abandon_round(&session_id, handle.as_ref()).await;
            self.settle_failure(agent_id, START_FAILED).await;
            return Err(error);
        }

        // 进度上报表在提交之前登记：与三种执行形态同口径（见 [`SubagentProgress::track`]）。
        if let (Some(tracking), Some(handle)) = (&self.tracking, &handle) {
            tracking.progress.track(session_id.clone(), handle.clone());
        }

        // 选项必须与首次派发逐字段一致：运行时对同一实例做整体比较，差一个字段就是
        // `AgentOptionsConflict`，用户看到的是“续命失败”而不是配置漂移。
        let mut request = RunAgentRequest::new(
            session_id.clone(),
            Prompt::text(message),
            agent_options(&plan),
        );
        // 轮次预算按记录里的计划重建：续命是同一身份上的新一次 Run，预算不能因为恢复
        // 而悄悄消失；跨重启读回的记录不保留这个字段（台账不落盘它），保持不额外限制。
        request.limits.max_turns = plan.presenter.max_turns;
        let receipt = match self.runtime.api.run_agent(request).await {
            Ok(receipt) => receipt,
            Err(error) => {
                self.abandon_round(&session_id, handle.as_ref()).await;
                self.settle_failure(agent_id, START_FAILED).await;
                return Err(crate::error::agent_error(error));
            }
        };
        // 受理之后立刻把新的提交标识写回台账：续命是同一身份上的新一次运行，旧的标识已经
        // 属于上一次尝试，这里必须换成这一次的。写台账失败只记 WARN——运行已经受理，缺一个
        // 编号不该让续命报错。
        if let Err(error) = results
            .attach_submission(agent_id, receipt.submission_id.as_str())
            .await
        {
            tracing::warn!(
                target: crate::SUBAGENT_LOG_TARGET,
                agent_id = %agent_id,
                code = error.code(),
                "the resumed submission could not be recorded in the dispatch ledger"
            );
        }
        Ok(OpenedRound {
            handle,
            receipt,
            session_id,
        })
    }

    /// 登记唤醒轮次的任务：后台形态、`task_id` = 子代理标识、带取消钩子。
    ///
    /// 登记簿把已终态的同 id 记录重开为新记录（`is_resume` 由它自己点亮，`TaskStop` 与通用
    /// 取消接口经取消钩子可用，收场时任务输出文件与完成通知都属于这一轮）。在册记录仍在
    /// 运行时登记被拒（`InvalidInput`）：首轮监控把派发台账写成终态之后、任务端口结算之前
    /// 有一个微小窗口会撞上一次拒绝，这里做有界重试吸收它；持续被拒说明上一轮任务真的没收
    /// 场，按失败报出——这一错误**不**触发登记簿里任何状态变化，调用方（[`Self::open_round`]）
    /// 负责把台账结算回终态。
    async fn register_round(
        &self,
        plan: &DispatchPlan,
    ) -> Result<TaskHandle, AgentCoordinationError> {
        let Some(tracking) = &self.tracking else {
            // open_round 在调用前已确认跟踪端口在场；这里只保留一个可编译的兜底。
            return Err(AgentCoordinationError::Internal {
                detail: PREVIOUS_ROUND_UNSETTLED_DETAIL.to_owned(),
            });
        };
        let results: Arc<dyn SubagentResults> = Arc::new(self.results());
        let registration = registration(plan, false);
        let cancel: CancelHook = cancel_hook(Arc::clone(&self.runtime), results, plan);
        let mut attempts = 0;
        loop {
            match tracking
                .task_runtime
                .register(registration.clone(), Some(Arc::clone(&cancel)))
            {
                Ok(receipt) => return Ok(receipt.handle),
                // 同 id 在册记录仍在运行：多半是上一轮结算的在途窗口，重试吸收。
                Err(TaskError::InvalidInput { .. }) if attempts < REGISTER_ATTEMPTS => {
                    attempts += 1;
                    tokio::time::sleep(REGISTER_RETRY_INTERVAL).await;
                }
                Err(TaskError::InvalidInput { .. }) => {
                    return Err(AgentCoordinationError::Internal {
                        detail: format!(
                            "agent {} cannot be woken: {PREVIOUS_ROUND_UNSETTLED_DETAIL}",
                            plan.agent_id
                        ),
                    });
                }
                Err(error) => return Err(crate::error::task_error(error)),
            }
        }
    }

    /// 前半段失败后的清理：删掉进度表项，把已登记的任务按“起步失败”结算。
    ///
    /// 运行没有开始，任务不能停在 `Running` 上（与后台形态的起步失败同一口径）；结算失败只记
    /// WARN——错误本身已经要返回给调用方，收尾失败是另一件事。
    async fn abandon_round(&self, session_id: &SessionId, handle: Option<&TaskHandle>) {
        let Some(tracking) = &self.tracking else {
            return;
        };
        tracking.progress.forget(session_id);
        let Some(handle) = handle else {
            return;
        };
        settle_task(tracking.task_runtime.as_ref(), handle);
    }

    /// 用与在途 activation 表同一个结算入口收场唤醒轮次（续命路径）。
    ///
    /// 有任务句柄：构造与监控任务同一形状的 [`TrackedRun`] 调 [`settle`]——台账终态、元数据、
    /// 任务端口与用量一次落地，终止认领与报告归属的裁决也在同一次写锁内完成。没有句柄（静默
    /// 计划或未注入跟踪端口）：退化为只结算台账，入口统一为
    /// [`SubagentResults::settle_background_classified`]（分类与终态原子写入）。
    ///
    /// 结算分支的失败已经在 [`settle`] 内部按口径记 WARN，这里不再二次报错：调用方要的是
    /// “这一轮收场成什么”，收尾写不进去是另一件事。
    async fn settle_round(
        &self,
        round: &OpenedRound,
        parent_session: &SessionId,
        agent_id: &AgentId,
        settled: Settled,
    ) {
        // 等待已经返回：这次运行不会再有轮次，先删进度表项（与后台形态同一收尾口径）。
        if let Some(tracking) = &self.tracking {
            tracking.progress.forget(&round.session_id);
        }
        match (&round.handle, &self.tracking) {
            (Some(handle), Some(tracking)) => {
                let run = TrackedRun {
                    runtime: Arc::clone(&self.runtime),
                    results: Arc::new(self.results()),
                    task_runtime: Arc::clone(&tracking.task_runtime),
                    progress: Arc::clone(&tracking.progress),
                    workspace: Arc::clone(&tracking.workspace),
                    handle: handle.clone(),
                    submission: round.receipt.submission_id.clone(),
                    agent_id: agent_id.clone(),
                    session_id: round.session_id.clone(),
                    parent_session: parent_session.clone(),
                    // 唤醒轮次沿用既有子会话的工作目录：没有本轮新建的副本，也就没有可收尾的租约。
                    lease: None,
                };
                let _ = settle(&run, settled).await;
            }
            _ => {
                let results = self.results();
                if let Err(error) = results
                    .settle_background_classified(
                        parent_session,
                        agent_id,
                        &round.receipt.submission_id,
                        settled.status,
                        settled.summary.as_deref(),
                        settled.error_type,
                    )
                    .await
                {
                    tracing::warn!(
                        target: crate::SUBAGENT_LOG_TARGET,
                        agent_id = %agent_id,
                        code = error.code(),
                        "the resumed run could not be settled in the dispatch ledger"
                    );
                }
            }
        }
    }

    /// 把投递受理的唤醒轮次交给在途 activation 表（投递路径）。
    ///
    /// 有任务句柄：登记 [`TrackedRun`]，监控任务等终态并按运行报告结算台账、元数据与任务端口
    /// ——任务输出文件由此得到本轮的新摘要，完成通知也由此重新点亮。没有句柄（静默计划或未
    /// 注入跟踪端口）：登记 [`SilentRun`]（无任务监控），收场只结算台账。
    ///
    /// 表已关闭（代次退出）只记 WARN：运行已经受理，写不进监控不改写投递结果——与后台形态
    /// 受理后的同一步口径一致。
    fn track_round(&self, parent_session: &SessionId, agent_id: &AgentId, round: &OpenedRound) {
        let Some(tracking) = &self.tracking else {
            return;
        };
        let results: Arc<dyn SubagentResults> = Arc::new(self.results());
        let submission = round.receipt.submission_id.clone();
        let session_id = round.session_id.clone();
        let tracked = match &round.handle {
            Some(handle) => tracking.activations.track(TrackedRun {
                runtime: Arc::clone(&self.runtime),
                results,
                task_runtime: Arc::clone(&tracking.task_runtime),
                progress: Arc::clone(&tracking.progress),
                workspace: Arc::clone(&tracking.workspace),
                handle: handle.clone(),
                submission,
                agent_id: agent_id.clone(),
                session_id,
                parent_session: parent_session.clone(),
                // 唤醒轮次沿用既有子会话的工作目录：没有本轮新建的副本，也就没有可收尾的租约。
                lease: None,
            }),
            None => tracking.activations.track_silent(SilentRun {
                runtime: Arc::clone(&self.runtime),
                results,
                workspace: Arc::clone(&tracking.workspace),
                submission,
                agent_id: agent_id.clone(),
                session_id,
                parent_session: parent_session.clone(),
                lease: None,
            }),
        };
        if let Err(error) = tracked {
            tracing::warn!(
                target: crate::SUBAGENT_LOG_TARGET,
                agent_id = %agent_id,
                code = error.code(),
                "the delivered wake-up run could not be tracked by the activations table; its terminal state is left to the next query"
            );
        }
    }
}

impl SubagentRecovery for RecoveryLayer {
    /// 见 [`SubagentRecovery::resume_stopped`]。
    fn resume_stopped<'a>(
        &'a self,
        parent_session: &'a SessionId,
        agent_id: &'a AgentId,
        message: &'a str,
    ) -> BoxFuture<'a, Result<ResumeResult, AgentCoordinationError>> {
        Box::pin(async move {
            let round = self.open_round(parent_session, agent_id, message).await?;
            let report = match self
                .runtime
                .api
                .wait_submission(&round.session_id, &round.receipt.submission_id)
                .await
            {
                Ok(report) => report,
                Err(error) => {
                    // 等待失败：与监控任务同一口径结算（`Failed` + 固定摘要，已登记的任务一并
                    // 结算），再如实报出上游错误。
                    self.settle_round(&round, parent_session, agent_id, Settled::not_awaited())
                        .await;
                    return Err(crate::error::agent_error(error));
                }
            };

            // 续命等到收场：结算走与在途 activation 表同一个入口（唯一的结算链路）。状态、摘要
            // 与分类都来自 [`Settled::from_report`] 里的 [`project_outcome`] 投影——在途 activation
            // 表用的是同一个投影，一次运行不会因为“谁在等它”而在台账上落地成两个不同的终态。
            self.settle_round(
                &round,
                parent_session,
                agent_id,
                Settled::from_report(report),
            )
            .await;

            // 返回台账里的状态：调用方看到的与随后查到的必须是同一个值。
            let status = self
                .results()
                .get_result(parent_session, agent_id)
                .await?
                .status;
            Ok(ResumeResult {
                agent_id: agent_id.clone(),
                submission_id: round.receipt.submission_id.as_str().to_owned(),
                status,
            })
        })
    }

    /// 见 [`SubagentRecovery::deliver`]。
    fn deliver<'a>(
        &'a self,
        parent_session: &'a SessionId,
        agent_id: &'a AgentId,
        message: &'a str,
    ) -> BoxFuture<'a, Result<SubagentMessageResult, AgentCoordinationError>> {
        Box::pin(async move {
            // 投递只到“受理”为止：这一轮的终态由在途 activation 表的监控任务结算，工具调用不等它。
            let round = self.open_round(parent_session, agent_id, message).await?;
            // 受理成功：交给在途 activation 表——与首轮后台派发同一条登记、跟踪、结算链路。
            self.track_round(parent_session, agent_id, &round);
            Ok(SubagentMessageResult {
                agent_id: agent_id.clone(),
                status: SubagentStatus::Running,
                queued: false,
                submission_id: round.receipt.submission_id.as_str().to_owned(),
            })
        })
    }

    /// 见 [`SubagentRecovery::candidates`]：筛选口径在 [`candidates`]。
    fn candidates<'a>(
        &'a self,
        parent_session: &'a SessionId,
    ) -> BoxFuture<'a, Result<Vec<RecoveryCandidate>, AgentCoordinationError>> {
        Box::pin(async move { self.candidate_list(parent_session).await })
    }

    /// 见 [`SubagentRecovery::batch_recover`]：批量与候选同源，实现在 [`candidates`]。
    fn batch_recover<'a>(
        &'a self,
        parent_session: &'a SessionId,
        agent_ids: &'a [AgentId],
    ) -> BoxFuture<'a, Result<RecoveryPipelineResult, AgentCoordinationError>> {
        Box::pin(async move { self.recover_batch(parent_session, agent_ids).await })
    }
}
#[cfg(test)]
#[path = "../../../tests/unit/subagent/recovery/tests.rs"]
mod tests;
