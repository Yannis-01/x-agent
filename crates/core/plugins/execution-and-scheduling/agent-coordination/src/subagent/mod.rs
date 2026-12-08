//! 子代理的进程内状态、派发门控、定义解析、派发层、三种执行形态、结果层与恢复层。
//!
//! [`types`] 放进程内的派发记录（台账记录）、派发层算出的执行计划与父会话状态容器；[`gating`] 放
//! [`gating::DispatchGate`]——深度校验、同会话并发计数与台账读写的唯一入口；[`definition`] 放
//! [`definition::DefinitionLayer`]——按 `agent_type` 从子代理目录取定义，翻译成派发直接可用的
//! [`definition::ResolvedDefinition`]；[`dispatch`] 放 [`dispatch::DispatchLayer`]——形态判定、
//! 深度计算与门控的唯一入口，产出 [`dispatch::PlannedDispatch`]（执行计划 + 已占用的门控槽位）；
//! 执行实现按形态分三个文件：[`execute_sync`] 的 [`execute_sync::SyncExecution`] 阻塞到终态，
//! [`execute_background`] 的 [`execute_background::BackgroundExecution`] 登记任务后立即返回（端口
//! 不可用时降级同步），[`execute_inherited`] 的 [`execute_inherited::InheritedExecution`] 分叉父
//! 会话后按后台推进（缺能力时在分叉之前拒绝）；[`result`] 的 [`result::ResultLayer`] 是台账的
//! 唯一写入口——登记、终态去重、查询与批量等待；[`recovery`] 的 [`recovery::RecoveryLayer`]
//! 在既有子代理身份上续跑（不新建会话），并据此算出恢复候选。
//!
//! 模块边界按“谁拥有状态”划分：派发层不自己留计数器，终止、结果与恢复也不各自扫一遍记录，
//! 而是共用这里的容器。定义层不缓存目录，也不决定执行形态；派发层不回查定义目录，也不建会话。
//! 执行层只读计划、不再判断形态；结果层只管台账；恢复层复用执行层的
//! `execute_sync::agent_options`，保证续命的运行选项与首次派发逐字段一致。
//!
//! # 协调器
//!
//! [`SubagentCoordinator`] 是五层对外的聚合入口（[`Subagent`] 端口）：定义解析 → 形态判定与
//! 门控 → 台账登记 → 按形态执行 → 槽位归还 → 台账结算，顺序固定。三种执行实现各自注入一次
//! （裁决 47），协调器只按 [`types::DispatchPlan::form`] 选择，不判断形态、不回查目录。
//!
//! # 槽位归还时机（裁决 48）
//!
//! - `Sync`：`execute` 返回即归还。同步形态本来就阻塞到子代理终态，返回就是收场。
//! - `Background` / `InheritFork`：`execute` 返回（受理）即归还。运行本身继续在自己的轮次里
//!   推进，直到任务服务接管计数之前都不算进并发上限。
//!
//! 因此当前的并发上限只统计“在途的 `execute` 调用”，而**不是**“正在跑的子代理”：异步形态受理
//! 之后就不再占名额。这是有意的取舍——门控不能借“还在跑”把并发名额长期占住，否则一个长跑
//! 的后台子代理会把父会话的派发额度耗死；真正的并发约束要等任务服务持有计数后再补。
//!
//! # 台账期限（裁决 49）
//!
//! 门控里的两张表（按父会话的计数与记录、按子代理的深度）**从不逐条淘汰**：它们活在进程里，
//! 随插件代次一起销毁——装配任务在代次退出时 `defer` 回收整份门控，那里是唯一的清理点。协调器
//! 因此不做“顺手清理”，也不会在派发、终止或续命的路径上删除别人的记录：一条记录从登记到进程
//! 结束都读得到，恢复候选与结果查询依赖的正是这个不变量。
//!
//! # 异步形态的终态归属（裁决 50）
//!
//! 装配完成之前，后台与继承型子代理**不会**走到终态：它们的终态由任务服务在收场时结算，而任务
//! 服务还没有接线。协调器在受理时把记录写成 `Running`（见 [`SubagentResults::attach_task`]），
//! 之后不再改写它。调用方因此不能把“非终态的后台记录”当成卡死：那是正常运行中的事实，查询与
//! 列表都会如实显示 `Running`，只有任务服务接上之后才会出现 `Completed`/`Failed`/`Terminated`。

use std::sync::Arc;

use agent_coordination_contracts::AgentCoordinationError;
use agent_coordination_contracts::ports::{CancelOrigin, TaskId, TaskRuntimePort};
use agent_coordination_contracts::subagent::{
    BoxFuture, CallerContext, DispatchInput, DispatchResult, RecoveryCandidate,
    RecoveryPipelineResult, ResumeResult, Subagent, SubagentForm, SubagentResult, SubagentStatus,
    SubagentTask, TerminateResult,
};
use agent_runtime_contracts::services::execution_and_scheduling::AgentRuntimeService;
use core_contracts::{AgentId, SessionId};

use self::definition::SubagentDefinition;
use self::result::record_is_terminal;

pub mod definition;
pub mod dispatch;
pub mod execute_background;
pub mod execute_inherited;
pub mod execute_sync;
pub mod gating;
pub mod recovery;
pub mod result;
pub mod types;

pub use dispatch::{DispatchLayer, PlannedDispatch, SubagentDispatch};
pub use execute_background::BackgroundExecution;
pub use execute_inherited::InheritedExecution;
pub use execute_sync::{SubagentExecution, SyncExecution};
pub use recovery::{RecoveryLayer, SubagentRecovery};
pub use result::{
    RESULT_MAX_CHARS, ResultLayer, SubagentResults, WAKEUP_SUMMARY_MAX_CHARS, truncate_tail,
};

/// 终止时写进台账的固定摘要：说明是谁结束了这次运行。
const TERMINATED_BY_CALLER: &str = "terminated by caller";

/// 协调器的上游依赖，全部按 trait 注入，便于测试替换。
///
/// 每个字段只出现一次，且都是对象安全的端口（[`Subagent`] 的八个方法都返回 [`BoxFuture`]）：
/// 协调器因此不依赖任何具体实现，装配方可以在测试里把任意一层换成替身。
pub struct SubagentPorts {
    /// 定义层：把请求里的 `agent_type` 解析成派发可用的定义。
    pub definition: Arc<dyn SubagentDefinition>,
    /// 派发层：形态判定、深度计算与门控（产出执行计划与已占用的槽位）。
    pub dispatch: Arc<dyn SubagentDispatch>,
    /// 同步执行：阻塞到子代理终态，不登记任务。
    pub sync: Arc<dyn SubagentExecution>,
    /// 后台执行：登记任务后立即返回，任务运行时不可用时降级同步。
    pub background: Arc<dyn SubagentExecution>,
    /// 继承型执行：分叉父会话后按后台推进，缺能力时在分叉之前拒绝。
    pub inherited: Arc<dyn SubagentExecution>,
    /// 结果层：台账的唯一写入口，也是查询、列表与批量等待的来源。
    pub results: Arc<dyn SubagentResults>,
    /// 恢复层：续命已停止的子代理、算出恢复候选、批量恢复。
    pub recovery: Arc<dyn SubagentRecovery>,
    /// 任务运行时端口：终止时请求 `stop`，可用性由它自己回答。
    pub task_runtime: Arc<dyn TaskRuntimePort>,
    /// 代理运行时服务：终止时按会话 `abort` 活动 Run 再 `dispose` 实例。
    ///
    /// 它不是 trait 端口而是服务句柄：契约里 `abort`/`dispose` 是 `AgentRuntimeApi` 上的
    /// `BoxFuture` 方法，而同一进程只应有一个运行时实例，因此按 `Arc` 共享而不是每次重新解析。
    pub runtime: Arc<AgentRuntimeService>,
}

/// 子代理协调器：五层实现、任务运行时端口与运行时服务的聚合入口。
///
/// 协调器自己不持有可变状态：台账在门控里，运行状态在运行时里，任务状态在任务端口里。它只按
/// 固定顺序调用上游，因此装配方可以把任意一层换成替身而不改调用方。
pub struct SubagentCoordinator {
    /// 全部注入的上游依赖；构造之后不再变化。
    ports: SubagentPorts,
}

impl SubagentCoordinator {
    /// 用一组按 trait 注入的依赖构造协调器。
    ///
    /// 构造不做任何能力探测：后台可用性由派发层在装配时取快照，任务运行时端口在终止时才被问
    /// 可用性。测试按同样的形状注入替身。
    pub fn new(ports: SubagentPorts) -> Self {
        Self { ports }
    }

    /// 按执行形态取实现：裁决 47 要求三种实现各自注入，协调器只做选择。
    fn execution(&self, form: SubagentForm) -> &Arc<dyn SubagentExecution> {
        match form {
            SubagentForm::Sync => &self.ports.sync,
            SubagentForm::Background => &self.ports.background,
            SubagentForm::InheritFork => &self.ports.inherited,
        }
    }

    /// 成功路径的台账结算：同步形态写终态，异步形态记录任务编号。
    ///
    /// 异步形态刚被受理、运行还在进行，写终态会谎报“已经结束”；它的终态由任务侧在收场时通知
    /// （[`SubagentResults::notify_terminal`] 只接受终态，本来也写不进去）。降级同步的后台请求
    /// 返回的是 [`DispatchResult::Sync`]，因此照样写 `Completed`。
    ///
    /// 结算失败只记一条固定告警：调用方拿到的是执行结果，台账写不进去是另一件事。
    async fn record_success(&self, agent_id: &AgentId, result: &DispatchResult) {
        let results = self.ports.results.as_ref();
        let settled = match result {
            DispatchResult::Sync(sync) => {
                results
                    .notify_terminal(agent_id, SubagentStatus::Completed, sync.content.as_deref())
                    .await
            }
            DispatchResult::Background(background) => {
                results
                    .attach_task(agent_id, background.task_id.clone())
                    .await
            }
            DispatchResult::Inherited(inherited) => {
                results
                    .attach_task(agent_id, inherited.task_id.clone())
                    .await
            }
        };
        if let Err(error) = settled {
            tracing::warn!(
                agent_id = %agent_id,
                code = error.code(),
                "the successful dispatch could not be settled in the dispatch ledger"
            );
        }
    }

    /// 失败路径的台账结算：写终态（取消记为 `Terminated`）与稳定失败分类。
    ///
    /// 原始错误由 [`Subagent::dispatch`] 原样返回，这里只负责让台账记住“这次运行没有跑成、为什么”：
    /// 留在 `Pending` 上的记录会让这个子代理永远“看起来还没开始”。
    ///
    /// 结算本身失败只记一条固定告警：调用方要的是“这次派发为什么失败”，台账写不进去是另一件
    /// 事，不该把它替换掉原错误。
    async fn record_failure(&self, agent_id: &AgentId, error: &AgentCoordinationError) {
        let status = if matches!(error, AgentCoordinationError::Cancelled) {
            SubagentStatus::Terminated
        } else {
            SubagentStatus::Failed
        };
        let results = self.ports.results.as_ref();
        if let Err(settle) = results.notify_terminal(agent_id, status, None).await {
            tracing::warn!(
                agent_id = %agent_id,
                code = settle.code(),
                "the failed dispatch could not be settled in the dispatch ledger"
            );
            return;
        }
        if let Err(settle) = results.classify_failure(agent_id, Some(error.code())).await {
            tracing::warn!(
                agent_id = %agent_id,
                code = settle.code(),
                "the failed dispatch could not be classified in the dispatch ledger"
            );
        }
    }

    /// 请求任务运行时终止已登记的任务；端口不可用或结算失败都只记一条固定告警。
    ///
    /// 终止的结论不依赖任务侧：子代理已经在运行时里被中断，任务台账只是记账；接口失败说明任务
    /// 已经随进程重启消失或被别处结算，不需要重试，也不该把终止报成失败。
    fn stop_task(&self, agent_id: &AgentId, task_id: Option<&TaskId>) {
        let Some(task_id) = task_id else {
            return;
        };
        if !self.ports.task_runtime.is_available() {
            return;
        }
        if self
            .ports
            .task_runtime
            .stop(task_id, CancelOrigin::Parent)
            .is_err()
        {
            tracing::warn!(
                agent_id = %agent_id,
                "the task of the terminated subagent could not be stopped"
            );
        }
    }
}

impl Subagent for SubagentCoordinator {
    /// 见 [`Subagent::dispatch`] 与模块文档的步骤说明。
    ///
    /// 步骤顺序是契约：定义解析 → 形态判定与门控 → 台账登记 → 按形态执行 → 归还槽位 →
    /// 台账结算。任何一步失败都在那一步返回，失败不留计划、不占槽位、不创建会话。
    fn dispatch<'a>(
        &'a self,
        input: DispatchInput,
        caller: CallerContext,
    ) -> BoxFuture<'a, Result<DispatchResult, AgentCoordinationError>> {
        Box::pin(async move {
            // 1. 定义解析：请求里的 `agent_type` 决定系统提示、工具策略、模型与权限模式。
            let resolved = self
                .ports
                .definition
                .resolve_definition(input.agent_type.as_deref(), &caller)
                .await?;
            // 2. 形态判定 + 门控：被拒绝的请求不产生计划、不占槽位，也不创建会话。
            let PlannedDispatch { plan, slot } = self
                .ports
                .dispatch
                .route_and_gate(resolved, &input, &caller)
                .await?;
            let agent_id = plan.agent_id.clone();
            // 3. 台账登记（`Pending`）：先登记再执行，起步失败也能在台账里找到这次尝试。
            self.ports.results.register(plan.clone()).await?;
            // 4. 按形态选执行实现；形态之外的差异都在实现里。
            let result = self.execution(plan.form).execute(plan).await;
            // 5. 槽位在 `execute` 返回后立即归还，理由见模块文档的裁决 48 一节。
            slot.release();
            // 6. 台账结算：成功与失败都要落，且不改变返回给调用方的结果。
            match &result {
                Ok(result) => self.record_success(&agent_id, result).await,
                Err(error) => self.record_failure(&agent_id, error).await,
            }
            // 7. 原样返回执行结果（包括错误）。
            result
        })
    }

    /// 见 [`Subagent::terminate`] 与模块文档的步骤说明。
    ///
    /// 归属同时比对调用方的代理与会话：同一父会话里另一个代理也不能终止别人的子代理，跨会话
    /// 的同名代理更不行（子代理标识全局唯一，但记录里的父会话才是归属的完整事实）。
    ///
    /// 成功路径先中断再释放，然后才写台账；台账写入失败**不把已经完成的终止变成错误**——
    /// 子代理确实已被中断，这里只记一条固定告警，并返回从台账读回的状态（读不回来时按
    /// `Terminated` 报，因为运行时的中断已经发生）。
    ///
    /// `aborted`/`disposed` 如实报告这次终止动到了什么：已经收场（终态或写过终态时间）的记录两者
    /// 都是 `false`（幂等返回，不碰运行时）；`Pending` 的记录 `aborted` 为 `false`——它只登记了
    /// 执行计划，还没有活动 Run 可中断；其余（`Running`）记录两者都是 `true`。
    fn terminate<'a>(
        &'a self,
        caller: &'a CallerContext,
        agent_id: &'a AgentId,
    ) -> BoxFuture<'a, Result<TerminateResult, AgentCoordinationError>> {
        Box::pin(async move {
            // 1. 台账是唯一的归属事实源：没有记录是“代理不存在”，记录不归调用方是“没权限”。
            let record = self.ports.results.record(agent_id).await?;
            if record.plan.caller.agent_id != caller.agent_id
                || record.plan.parent_session_id != caller.session_id
            {
                return Err(AgentCoordinationError::NotOwner {
                    agent_id: agent_id.to_string(),
                });
            }
            // 2. 已经收场：没有可中断的 Run，也没有可结算的排队输入。不碰运行时，幂等返回。
            if record_is_terminal(&record) {
                return Ok(TerminateResult {
                    agent_id: agent_id.clone(),
                    status: record.status,
                    aborted: false,
                    disposed: false,
                });
            }
            // 3. 先中断活动 Run、再释放实例。`abort` 是 Run 级的：实例与子会话保留，后续仍可续命。
            let session_id = SessionId::from(agent_id.as_str());
            self.ports
                .runtime
                .api
                .abort(&session_id)
                .await
                .map_err(crate::error::agent_error)?;
            self.ports
                .runtime
                .api
                .dispose(&session_id)
                .await
                .map_err(crate::error::agent_error)?;
            // 4. 后台任务按父级来源终止；没有任务编号（同步形态）时这一步什么也不做。
            self.stop_task(agent_id, record.task_id.as_ref());
            // 5. 台账终态：摘要固定，说明是谁结束的。写入失败只告警——运行时的中断已经发生，
            //    不能因为记不上账就把一次成功的终止报成失败。
            if let Err(error) = self
                .ports
                .results
                .notify_terminal(
                    agent_id,
                    SubagentStatus::Terminated,
                    Some(TERMINATED_BY_CALLER),
                )
                .await
            {
                tracing::warn!(
                    agent_id = %agent_id,
                    code = error.code(),
                    "the terminated subagent could not be settled in the dispatch ledger"
                );
            }
            // 6. 返回台账读回的状态：调用方看到的与随后查询到的是同一个值。
            let status = match self.ports.results.record(agent_id).await {
                Ok(record) => record.status,
                Err(error) => {
                    tracing::warn!(
                        agent_id = %agent_id,
                        code = error.code(),
                        "the terminated subagent could not be read back from the dispatch ledger"
                    );
                    SubagentStatus::Terminated
                }
            };
            // 7. 如实报告这次终止动到了什么（契约的 `TerminateResult` 文档：没有可中断或可结算的
            //    对象时为 `false`）。能在第 2 步之后走到这里，说明记录此前不是终态，因此"排队
            //    输入"这一侧确实有可结算对象（`disposed = true`）。`aborted` 的判据是"是否已经
            //    有过一次被运行时受理的提交"：`submission_id` 已回填（含同步形态在 `run_agent`
            //    之后、终态之前的 `Pending`）或状态已不是 `Pending` 时为真；只有"只登记了计划、
            //    还没提交过运行"的记录为假。
            let aborted =
                record.submission_id.is_some() || record.status != SubagentStatus::Pending;
            Ok(TerminateResult {
                agent_id: agent_id.clone(),
                status,
                aborted,
                disposed: true,
            })
        })
    }

    /// 见 [`Subagent::resume_stopped`]：续命是恢复层的职责，协调器只转发。
    fn resume_stopped<'a>(
        &'a self,
        agent_id: &'a AgentId,
        message: &'a str,
    ) -> BoxFuture<'a, Result<ResumeResult, AgentCoordinationError>> {
        self.ports.recovery.resume_stopped(agent_id, message)
    }

    /// 见 [`Subagent::query_recovery_candidates`]：候选扫描是恢复层的职责。
    fn query_recovery_candidates<'a>(
        &'a self,
        parent_session: &'a SessionId,
    ) -> BoxFuture<'a, Result<Vec<RecoveryCandidate>, AgentCoordinationError>> {
        self.ports.recovery.candidates(parent_session)
    }

    /// 见 [`Subagent::batch_recover`]：批量恢复是恢复层的职责。
    fn batch_recover<'a>(
        &'a self,
        parent_session: &'a SessionId,
        agent_ids: &'a [AgentId],
    ) -> BoxFuture<'a, Result<RecoveryPipelineResult, AgentCoordinationError>> {
        self.ports.recovery.batch_recover(parent_session, agent_ids)
    }

    /// 见 [`Subagent::get_subagent_result`]：结果视图由结果层投影。
    fn get_subagent_result<'a>(
        &'a self,
        agent_id: &'a AgentId,
    ) -> BoxFuture<'a, Result<SubagentResult, AgentCoordinationError>> {
        self.ports.results.get_result(agent_id)
    }

    /// 见 [`Subagent::wait_subagents`]：批量等待只按入参标识取快照。
    fn wait_subagents<'a>(
        &'a self,
        agent_ids: &'a [AgentId],
        timeout: Option<std::time::Duration>,
    ) -> BoxFuture<'a, Result<Vec<SubagentResult>, AgentCoordinationError>> {
        self.ports.results.wait_many(agent_ids, timeout)
    }

    /// 见 [`Subagent::list_subagents`]：列表按父会话分组，问到哪个会话就只回哪个会话的记录。
    fn list_subagents<'a>(
        &'a self,
        parent_session: &'a SessionId,
    ) -> BoxFuture<'a, Result<Vec<SubagentTask>, AgentCoordinationError>> {
        self.ports.results.list(parent_session)
    }
}
