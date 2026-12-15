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
//! 2. 提交受理后把**新的** submission 标识写回记录（`ResultLayer::attach_submission`）：旧标识属于
//!    上一次尝试，续命必须换成这一次的；写台账失败只记一条 WARN，不让续命报错。
//! 3. 运行收场后先写失败分类、再走 [`SubagentResults::notify_terminal`] 写终态（先分类后终态，
//!    避免盘上出现“Failed 但没有分类”的中间态）。
//! 4. 返回值里的状态是**从台账读回来的终态**，不是本地推断的“大致状态”：调用方看到的与随后
//!    查询到的是同一个值。
//!
//! 提交或等待失败时，本层先把记录结算回一个终态（`Failed` + `start_failed`/`run_failed`）再
//! 返回错误：留在 `Running` 上的记录会让这个子代理永远“看起来在跑”，后续查询与并发判断都会
//! 跟着错。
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
//! 同一张表由后台监控台账共用（[`crate::subagent::outcome`] 是唯一投影点）：同一个上游结果不会
//! 因为“谁在等它”而在台账上落地成两个不同的终态。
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

use std::sync::Arc;

use agent_coordination_contracts::AgentCoordinationError;
use agent_coordination_contracts::subagent::{
    BoxFuture, RecoveryAttempt, RecoveryCandidate, RecoveryCandidateErrorType,
    RecoveryCandidateStatus, RecoveryPipelineResult, ResumeResult, SubagentMessageResult,
    SubagentMetadataStore, SubagentStatus,
};
use agent_runtime_contracts::execution_and_scheduling::{Prompt, RunAgentReceipt, RunAgentRequest};
use agent_runtime_contracts::services::execution_and_scheduling::AgentRuntimeService;
use context_management_contracts::session::SessionError;
use context_management_contracts::session::service::SessionService;
use core_contracts::{AgentId, SessionId};

use crate::subagent::gating::DispatchGate;
use crate::subagent::ledger_store::{LedgerStoreLayer, PROCESS_CRASHED, project_restart};
use crate::subagent::outcome::{RUN_FAILED, START_FAILED, project_outcome};
use crate::subagent::result::{
    ALREADY_RUNNING_DETAIL, RESULT_MAX_CHARS, ResultLayer, SubagentResults, record_is_terminal,
    truncate_tail,
};
use crate::subagent::run_options::agent_options;

/// 批量恢复时代入的续接提示。
///
/// 批量恢复的入参只有标识（契约固定），没有调用方写的消息，因此用一个固定的续接提示：
/// 它要说清“从断点继续”，但不假装知道断点在哪——上下文由子会话转录与运行时装配。
const RESUME_PROMPT: &str = "Continue the interrupted task from where it stopped.";

/// 没有摘要时的固定文案（设计里写“无输出”）。
const NO_OUTPUT_SUMMARY: &str = "no output";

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
    /// 这一轮跑完才返回终态；投递是主代理继续驱动子代理的异步动作，受理即返回，终态由后台监控
    /// 台账或下一次查询结算。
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
}

impl RecoveryLayer {
    /// 用台账句柄、代理运行时服务、会话服务与元数据存储构造恢复层（进程内模式）。
    ///
    /// 装配方把与派发层/结果层**同一个** [`DispatchGate`] 的 `Arc`、与执行层同一份元数据存储
    /// 交给这里；测试按同样的形状包装替身。
    pub fn new(
        gate: Arc<DispatchGate>,
        runtime: Arc<AgentRuntimeService>,
        session: Arc<SessionService>,
        metadata_store: Arc<dyn SubagentMetadataStore>,
    ) -> Self {
        Self {
            gate,
            ledger: None,
            runtime,
            session,
            metadata_store,
        }
    }

    /// 构造带持久化台账的恢复层。
    pub(crate) fn with_ledger(
        gate: Arc<DispatchGate>,
        ledger: Arc<LedgerStoreLayer>,
        runtime: Arc<AgentRuntimeService>,
        session: Arc<SessionService>,
        metadata_store: Arc<dyn SubagentMetadataStore>,
    ) -> Self {
        Self {
            gate,
            ledger: Some(ledger),
            runtime,
            session,
            metadata_store,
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
                agent_id = %agent_id,
                code = error.code(),
                "the failed resume could not be settled in the dispatch ledger"
            );
        }
    }

    /// 续命与投递共用的前半段：校验终态 → 占位 → 打开既有子会话 → 提交一轮输入。
    ///
    /// 返回这次运行的会话标识与受理回执；调用方决定要不要等终态——续命等到收场，投递只看受理。
    ///
    /// 只有已经收场的子代理能续命：运行中的应该走“收消息继续”，Pending 的还没开始。这一层
    /// 检查给出精确原因；随后的 `begin_resume` 再做一次，并顺手占位。
    ///
    /// 收场的三种终态都放行：`Completed` 的记录是“继续一个跑完的子代理”（主代理投递消息走
    /// 这条），`Failed`/`Terminated` 是“重试一次失败或被中断的运行”。三者都是同一子代理身份
    /// 上的新一次运行，与恢复候选的过滤口径无关——候选只挑可自动重试的失败类型，投递不设这个
    /// 限制。
    ///
    /// 任何一步失败都把记录结算回 `Failed` + `start_failed` 并原样返回错误，不会把它悬在
    /// `Running` 上。
    async fn open_and_submit(
        &self,
        parent_session: &SessionId,
        agent_id: &AgentId,
        message: &str,
    ) -> Result<(SessionId, RunAgentReceipt), AgentCoordinationError> {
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

        // 占位：并发到达的第二次续命会在这里失败，而不是在同一身份上再开一条运行。
        results.begin_resume(parent_session, agent_id).await?;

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
            // 运行没有开始：结算成 `Failed` + `start_failed`，别把记录悬在 `Running` 上。
            self.settle_failure(agent_id, START_FAILED).await;
            return Err(error);
        }

        // 选项必须与首次派发逐字段一致：运行时对同一实例做整体比较，差一个字段就是
        // `AgentOptionsConflict`，用户看到的是“续命失败”而不是配置漂移。
        let mut request = RunAgentRequest::new(
            session_id.clone(),
            Prompt::text(message),
            agent_options(&record.plan),
        );
        // 轮次预算按记录里的计划重建：续命是同一身份上的新一次 Run，预算不能因为恢复
        // 而悄悄消失；跨重启读回的记录不保留这个字段（台账不落盘它），保持不额外限制。
        request.limits.max_turns = record.plan.presenter.max_turns;
        let receipt = match self.runtime.api.run_agent(request).await {
            Ok(receipt) => receipt,
            Err(error) => {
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
                agent_id = %agent_id,
                code = error.code(),
                "the resumed submission could not be recorded in the dispatch ledger"
            );
        }
        Ok((session_id, receipt))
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
            let (session_id, receipt) = self
                .open_and_submit(parent_session, agent_id, message)
                .await?;
            let report = match self
                .runtime
                .api
                .wait_submission(&session_id, &receipt.submission_id)
                .await
            {
                Ok(report) => report,
                Err(error) => {
                    self.settle_failure(agent_id, RUN_FAILED).await;
                    return Err(crate::error::agent_error(error));
                }
            };

            // 先分类、后终态（设计 D6）：候选过滤只认“Failed 且分类已知”，不要在盘上留下
            // 一段“失败但没有分类”的窗口。分类失败不阻断终态结算。
            //
            // 状态、摘要与分类都来自 [`project_outcome`]：后台监控台账用的是同一个投影，一次运行
            // 不会因为“谁在等它”而在台账上落地成两个不同的终态。
            let results = self.results();
            let projection = project_outcome(&report.outcome);
            if let Err(error) = results.classify(agent_id, projection.error_type).await {
                tracing::warn!(
                    agent_id = %agent_id,
                    code = error.code(),
                    "the resumed run could not be classified in the dispatch ledger"
                );
            }
            match results
                .notify_terminal(agent_id, projection.status, projection.summary.as_deref())
                .await
            {
                Ok(()) => {}
                // 记录在本轮收场之前已经被另一条链路（例如用户终止）写终态并移出内存：那次终态
                // 就是这条记录的结论，本次收场不改写它。`notify_terminal` 只读内存，因此这里收到
                // `AgentNotFound` 等价于“已经收场”，随后的状态读回会从盘上拿到同一个终态。
                Err(AgentCoordinationError::AgentNotFound { .. }) => {}
                Err(error) => return Err(error),
            }

            // 返回台账里的状态：调用方看到的与随后查到的必须是同一个值。
            let status = results.get_result(parent_session, agent_id).await?.status;
            Ok(ResumeResult {
                agent_id: agent_id.clone(),
                submission_id: receipt.submission_id.as_str().to_owned(),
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
            // 投递只到“受理”为止：这一轮的终态由后台监控台账或下一次查询结算，工具调用不等它。
            let (_session_id, receipt) = self
                .open_and_submit(parent_session, agent_id, message)
                .await?;
            Ok(SubagentMessageResult {
                agent_id: agent_id.clone(),
                status: SubagentStatus::Running,
                queued: false,
                submission_id: receipt.submission_id.as_str().to_owned(),
            })
        })
    }

    /// 见 [`SubagentRecovery::candidates`]。
    fn candidates<'a>(
        &'a self,
        parent_session: &'a SessionId,
    ) -> BoxFuture<'a, Result<Vec<RecoveryCandidate>, AgentCoordinationError>> {
        Box::pin(async move {
            // 本进程内存里仍有记录的标识是**活的**：磁盘上的 `Pending`/`Running` 只有内存里
            // 也没有时才是“上一进程遗留”，见模块文档“活跃记录不是候选”。
            let live = self.gate.session_state(parent_session).records();
            // 有持久化台账时以磁盘为准（重启后内存为空）；没有时退回内存，保持测试与未接线装配。
            let mut records = match &self.ledger {
                Some(ledger) => ledger
                    .list(parent_session)
                    .await?
                    .into_iter()
                    .map(|record| match live.get(&record.plan.agent_id) {
                        // 同一条记录在内存里也有：内存是这次进程的当前事实（刚续命时它已被
                        // 重新打开为 `Running`，盘上那条还停在上一次运行），不能做重启投影。
                        Some(current) => current.clone(),
                        None => project_restart(&record, false),
                    })
                    .collect::<Vec<_>>(),
                None => live.values().cloned().collect(),
            };
            records.sort_by(|left, right| left.plan.agent_id.cmp(&right.plan.agent_id));
            let mut candidates = Vec::new();
            for record in &records {
                let error_type = match (record.status, record.error_type.as_deref()) {
                    // 上游失败：分类已知才列出来。分类来源见设计的 C8 前置项。
                    (SubagentStatus::Failed, Some(raw)) => candidate_error_type(Some(raw)),
                    // 进程中断：重启后把上一进程遗留的 Pending/Running 投影成 Terminated +
                    // process_crashed，它们可以续命，也应该出现在候选列表里。
                    (SubagentStatus::Terminated, Some(PROCESS_CRASHED)) => {
                        Some(RecoveryCandidateErrorType::ProcessCrashed)
                    }
                    // `Terminated` 但分类不是进程中断（用户终止、续命失败等）可续命但不是候选。
                    _ => None,
                };
                let Some(error_type) = error_type else {
                    continue;
                };
                candidates.push(RecoveryCandidate {
                    agent_id: record.plan.agent_id.clone(),
                    error_type,
                    // 恢复永远由调用方通过 `batch_recover` 选择；不再做“后续是否成功”的
                    // 推荐等级比较（Completed 记录会被优先淘汰，这种比较在重启后不可靠）。
                    status: RecoveryCandidateStatus::RecommendedRetry,
                    summary: truncate_tail(
                        record
                            .summary
                            .as_deref()
                            .filter(|text| !text.trim().is_empty())
                            .unwrap_or(NO_OUTPUT_SUMMARY),
                        RESULT_MAX_CHARS,
                    ),
                });
            }
            Ok(candidates)
        })
    }

    /// 见 [`SubagentRecovery::batch_recover`]。
    fn batch_recover<'a>(
        &'a self,
        parent_session: &'a SessionId,
        agent_ids: &'a [AgentId],
    ) -> BoxFuture<'a, Result<RecoveryPipelineResult, AgentCoordinationError>> {
        Box::pin(async move {
            let candidates = self.candidates(parent_session).await?;
            let mut attempts = Vec::with_capacity(agent_ids.len());
            let mut rejected_agent_ids = Vec::new();

            for agent_id in agent_ids {
                if !candidates
                    .iter()
                    .any(|candidate| candidate.agent_id == *agent_id)
                {
                    // 未受理的标识原样回传：调用方据此区分“没救”和“救了但失败”。
                    rejected_agent_ids.push(agent_id.clone());
                    continue;
                }
                match self
                    .resume_stopped(parent_session, agent_id, RESUME_PROMPT)
                    .await
                {
                    Ok(_) => attempts.push(RecoveryAttempt {
                        agent_id: agent_id.clone(),
                        success: true,
                        error: None,
                    }),
                    // 单个失败只记在它自己那项上：错误码是稳定标识，不带上游自由文本。
                    Err(error) => attempts.push(RecoveryAttempt {
                        agent_id: agent_id.clone(),
                        success: false,
                        error: Some(error.code().to_owned()),
                    }),
                }
            }

            Ok(RecoveryPipelineResult {
                attempts,
                rejected_agent_ids,
            })
        })
    }
}

/// 台账里的 `error_type` → 恢复候选的失败类型；不在映射表里的值不构成候选。
///
/// 映射表只认**上游分类**（`rate_limit`/`api_error`/`no_response_requested`）与重启投影写入的
/// `process_crashed`。续命自己写入的稳定分类（`cancelled`/`closing`/`start_failed`/`faulted`/
/// `run_failed`，见 [`crate::subagent::outcome`]）一律落到 `_` 分支：续命已经试过一次，再自动
/// 重试同一条路径没有意义。
fn candidate_error_type(error_type: Option<&str>) -> Option<RecoveryCandidateErrorType> {
    match error_type? {
        "rate_limit" => Some(RecoveryCandidateErrorType::RateLimit),
        "api_error" => Some(RecoveryCandidateErrorType::ApiError),
        "no_response_requested" => Some(RecoveryCandidateErrorType::NoResponseRequested),
        "process_crashed" => Some(RecoveryCandidateErrorType::ProcessCrashed),
        _ => None,
    }
}

#[cfg(test)]
#[path = "../../tests/unit/subagent/recovery/tests.rs"]
mod tests;
