//! 子代理的进程内状态、派发门控、定义解析、派发层、执行形态、结果层与恢复层。
//!
//! [`types`] 放进程内的派发记录（台账记录）、派发层算出的执行计划与父会话状态容器；[`gating`] 放
//! [`gating::DispatchGate`]——深度校验、同会话并发计数与台账读写的唯一入口；[`definition`] 放
//! [`definition::DefinitionLayer`]——按 `agent_type` 从子代理目录取定义，翻译成派发直接可用的
//! [`definition::ResolvedDefinition`]；[`dispatch`] 放 [`dispatch::DispatchLayer`]——形态判定、
//! 深度计算与门控的唯一入口，产出 [`dispatch::PlannedDispatch`]（执行计划 + 已占用的门控槽位）；
//! 执行实现按形态分三个文件：[`execute_sync`] 的 [`execute_sync::SyncExecution`] 阻塞到终态，
//! [`execute_background`] 的 [`execute_background::BackgroundExecution`] 登记任务后立即返回（端口
//! 不可用时降级同步），[`execute_fork`] 的 [`execute_fork::ForkExecution`] 从父会话分叉出子会话
//! 后按后台推进——同一个骨架承载两种 fork：可跟踪的继承型（写台账与元数据、登记任务、缺能力时在
//! 分叉之前拒绝）与静默型（只留内存记录，不写盘、不登记任务）；[`metadata_store`] 的
//! [`metadata_store::MetadataStoreLayer`] 把一次派发的元数据落到父会话的 `subagents/` 目录
//! （`agent-<id>.meta.json`，同步、后台与继承型在建出子会话之后、`run_agent` 之前各调一次；
//! 静默 fork 不写）；[`background_ledger`] 的
//! [`background_ledger::BackgroundLedger`] 是异步形态唯一的等待方——受理后等终态，并按运行报告
//! 结算任务与派发记录；[`outcome`] 是“提交报告 → 台账状态/摘要/失败分类”的唯一投影点，后台
//! 收场与续命收场都从这里取结论；[`progress`] 的 [`progress::SubagentProgress`] 是 `task.progress`
//! 的唯一生产调用方——它观察子会话的轮次与工具调用事件，按轮把“最近一次工具”写进任务登记簿；[`result`] 的 [`result::ResultLayer`] 是台账的唯一写入口——
//! 登记、终态去重、查询与批量等待；[`recovery`] 的 [`recovery::RecoveryLayer`] 在既有子代理身份上
//! 续跑（不新建会话），并据此算出恢复候选。
//!
//! 模块边界按“谁拥有状态”划分：派发层不自己留计数器，终止、结果与恢复也不各自扫一遍记录，
//! 而是共用这里的容器。定义层不缓存目录，也不决定执行形态；派发层不回查定义目录，也不建会话。
//! 执行层只读计划、不再判断形态；选项装配只由 [`run_options::agent_options`] 完成，三种执行实现
//! 与续命都调用它，保证运行选项逐字段一致；结果层只管台账。
//!
//! # 协调器
//!
//! [`SubagentCoordinator`] 是各层对外的聚合入口（[`Subagent`] 端口）：定义解析 → 形态判定与
//! 门控 → 台账登记 → 按形态执行 → 槽位归还 → 台账结算，顺序固定。执行实现按形态各注入一次
//! （裁决 47），协调器只按 [`types::DispatchPlan::form`] 选择，不判断形态、不回查目录。
//!
//! # 槽位归还时机（裁决 48）
//!
//! - `Sync`：`execute` 返回即归还。同步形态本来就阻塞到子代理终态，返回就是收场。
//! - `Background` / `InheritFork` / `SilentFork`：`execute` 返回（受理）即归还。运行本身继续在
//!   自己的轮次里推进，直到任务服务接管计数之前都不算进并发上限。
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
//! 后台、继承型与静默 fork 在受理时把记录写成 `Running`（继承型与静默型见
//! [`SubagentResults::rekey`] 后的 `attach_submission`；静默记录没有任务编号，因此不经过
//! `attach_task`），此后不再由协调器改写。终态由后台监控台账在运行收场时结算：监控任务等
//! `wait_submission`，按运行报告结算任务与派发记录。调用方因此不能把“非终态的后台记录”当成
//! 卡死：从受理到收场之间它就是 `Running`，只有运行报告到达（或被终止链路抢先写成
//! `Terminated`）之后才会出现 `Completed`/`Failed`/`Terminated`。

use std::sync::Arc;

use agent_coordination_contracts::AgentCoordinationError;
use agent_coordination_contracts::ports::{CancelOrigin, TaskId, TaskRuntimePort};
use agent_coordination_contracts::subagent::{
    BoxFuture, CallerContext, DispatchInput, DispatchResult, RecoveryCandidate,
    RecoveryPipelineResult, ResumeResult, Subagent, SubagentForm, SubagentMessageResult,
    SubagentResult, SubagentStatus, SubagentTask, TerminateResult,
};
use agent_runtime_contracts::execution_and_scheduling::{Prompt, RunAgentRequest};
use agent_runtime_contracts::services::execution_and_scheduling::AgentRuntimeService;
use core_contracts::{AgentId, SessionId};
use permission_contracts::QuerySessionPermissionMode;

use self::definition::SubagentDefinition;
use self::run_options::agent_options;
use self::types::DispatchPlan;

pub mod background_ledger;
pub mod cancel;
pub mod definition;
pub mod dispatch;
pub mod execute_background;
pub mod execute_fork;
pub mod execute_sync;
pub mod gating;
pub mod isolation;
pub mod ledger_store;
pub mod metadata_store;
pub mod outcome;
pub mod progress;
pub mod recovery;
pub mod registration;
pub mod result;
pub mod run_options;
pub mod types;
pub mod workspace;

pub use background_ledger::BackgroundLedger;
pub use dispatch::{DispatchLayer, PlannedDispatch, SubagentDispatch};
pub use execute_background::BackgroundExecution;
pub use execute_fork::ForkExecution;
pub use execute_sync::{SubagentExecution, SyncExecution};
pub use metadata_store::MetadataStoreLayer;
pub use progress::SubagentProgress;
pub use recovery::{RecoveryLayer, SubagentRecovery};
pub use result::{
    BackgroundSettlement, RESULT_MAX_CHARS, ResultLayer, SubagentResults, TerminationClaim,
    WAKEUP_SUMMARY_MAX_CHARS, truncate_tail,
};
pub use workspace::SessionWorktreeWorkspace;

/// 终止时写进台账的固定摘要：说明是谁结束了这次运行。
const TERMINATED_BY_CALLER: &str = "terminated by caller";

/// 投递给尚未开始执行的子代理时的固定说明。
///
/// `Pending` 的记录还没提交过运行，输入没有可以排队的 Run；投递会与派发竞争同一份输入，
/// 因此固定拒绝，让调用方等这一轮开始后再发。
const NOT_STARTED_DETAIL: &str = "the subagent has not started yet";

/// 向运行中的子代理投递输入的一次提交：作为插队输入排在当前 Run 的下一轮。
///
/// 插队语义显式给值，不依赖运行时缺省；子代理标识与会话标识同值是派发层的约定。
fn run_request(agent_id: &AgentId, message: &str, plan: &DispatchPlan) -> RunAgentRequest {
    let mut request = RunAgentRequest::new(
        SessionId::from(agent_id.as_str()),
        Prompt::text(message.to_owned()),
        agent_options(plan),
    );
    // 运行中的子代理已经有一条在飞的 Run：这条输入必须排队到下一轮，而不是另开一条。
    request.steer = Some(true);
    request
}

/// 一次派发结果实际落在哪个子代理标识上。
///
/// 同步与后台形态取计划里铸造的标识；继承型与静默 fork 在分叉之后把记录与结果一起迁到子会话
/// 标识上，因此这里必须读结果而不是回看计划（计划已经被执行层消费）。
fn result_agent_id(result: &DispatchResult) -> &AgentId {
    match result {
        DispatchResult::Sync(sync) => &sync.agent_id,
        DispatchResult::Background(background) => &background.agent_id,
        DispatchResult::Inherited(inherited) => &inherited.agent_id,
        DispatchResult::SilentFork(silent) => &silent.agent_id,
    }
}

/// 权限服务返回的公开模式名 → 派发计划内部的 `snake_case` 模式名。
///
/// 不认识的名称不猜：返回 `None`，让子会话保持既有默认模式回退。
fn permission_mode_name(mode: String) -> Option<String> {
    match mode.as_str() {
        "default" => Some("default".to_owned()),
        "plan" => Some("plan".to_owned()),
        "acceptEdits" => Some("accept_edits".to_owned()),
        "dontAsk" => Some("dont_ask".to_owned()),
        "bypassPermissions" => Some("bypass_permissions".to_owned()),
        "auto" => Some("auto".to_owned()),
        _ => None,
    }
}

/// 协调器的上游依赖，全部按 trait 注入，便于测试替换。
///
/// 每个字段只出现一次，且都是对象安全的端口（[`Subagent`] 的九个方法都返回 [`BoxFuture`]）：
/// 协调器因此不依赖任何具体实现，装配方可以在测试里把任意一层换成替身。
pub struct SubagentPorts {
    /// 定义层：把请求里的 `agent_type` 解析成派发可用的定义。
    pub definition: Arc<dyn SubagentDefinition>,
    /// 派发层：形态判定、深度计算与门控（产出执行计划与已占用的槽位）。
    pub dispatch: Arc<dyn SubagentDispatch>,
    /// 同步执行：阻塞到子代理终态；以前台形态登记任务（登记事件与任务列表与后台一致，
    /// 收场通知带 `foreground` 标记，且可被通用任务取消接口停止）。
    pub sync: Arc<dyn SubagentExecution>,
    /// 后台执行：登记任务后立即返回，任务运行时不可用时降级同步。
    pub background: Arc<dyn SubagentExecution>,
    /// 继承型执行：分叉父会话后按后台推进，缺能力时在分叉之前拒绝。
    pub inherited: Arc<dyn SubagentExecution>,
    /// 静默 fork：同一个分叉骨架，但不写盘、不登记任务，只留内存记录。
    pub silent_fork: Arc<dyn SubagentExecution>,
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
    /// 父会话权限模式查询：子代理定义未声明模式时继承调用方会话的当前模式。
    ///
    /// 缺席或查询失败时保持既有回退行为（由会话/宿主决定默认模式），不把权限状态不可读
    /// 变成派发失败。
    pub parent_permission_mode: Option<Arc<dyn QuerySessionPermissionMode>>,
}

/// 子代理协调器：各层实现、任务运行时端口与运行时服务的聚合入口。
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

    /// 按执行形态取实现：裁决 47 要求实现按形态各自注入，协调器只做选择。
    fn execution(&self, form: SubagentForm) -> &Arc<dyn SubagentExecution> {
        match form {
            SubagentForm::Sync => &self.ports.sync,
            SubagentForm::Background => &self.ports.background,
            SubagentForm::InheritFork => &self.ports.inherited,
            SubagentForm::SilentFork => &self.ports.silent_fork,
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
            // 静默 fork 没有任务编号，终态由无任务监视在收场时写回内存记录；这里不做结算。
            DispatchResult::SilentFork(_) => Ok(()),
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
        // 先分类、后终态（设计 D6）：盘上不会出现“Failed 但没有分类”的中间态。
        if let Err(settle) = results.classify_failure(agent_id, Some(error.code())).await {
            tracing::warn!(
                agent_id = %agent_id,
                code = settle.code(),
                "the failed dispatch could not be classified in the dispatch ledger"
            );
        }
        if let Err(settle) = results.notify_terminal(agent_id, status, None).await {
            tracing::warn!(
                agent_id = %agent_id,
                code = settle.code(),
                "the failed dispatch could not be settled in the dispatch ledger"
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

    /// 释放一次尚未生效的终止认领：`abort`/`dispose` 失败时调用，让监控台账回到按报告结算。
    ///
    /// 只在 `stop` 之前调用：那一步之后终止意图已经落地，认领必须保留。释放失败只记一条固定
    /// 告警——调用方要拿到的是原始的中断/释放错误，不是“回滚也没成功”；记录仍是活的，监控台账
    /// 迟早会按报告结算它。父会话取调用方会话：台账与归属用的是同一个父会话。
    async fn release_claim(&self, parent_session: &SessionId, agent_id: &AgentId) {
        if let Err(error) = self
            .ports
            .results
            .release_termination(parent_session, agent_id)
            .await
        {
            tracing::warn!(
                agent_id = %agent_id,
                code = error.code(),
                "the termination claim could not be released after a failed termination"
            );
        }
    }

    /// 认领之后 `abort`/`dispose` 失败时的兜底结算：记录若已被监控台账写成终态（认领胜出、
    /// 按设计跳过 `finish`），任务登记簿还停在 `Running`；这里补一次 `stop`，让登记簿与派发
    /// 记录都收场。
    ///
    /// 只有“认领仍在、记录已终态”才补：认领被回滚（记录未收场）时监控台账会按运行报告结算，
    /// 任务由那次结算 `finish`，这里不能抢先写第二个终态；记录早已收场同理（终止在认领之前
    /// 就返回了，走不到这条路径）。父会话取调用方会话，与归属校验用的是同一个。
    async fn stop_task_settled_by_claim(
        &self,
        parent_session: &SessionId,
        agent_id: &AgentId,
        task_id: Option<&TaskId>,
    ) {
        let settled_by_claim = matches!(
            self.ports.results.record(parent_session, agent_id).await,
            Ok(record) if record.terminating && crate::subagent::result::record_is_terminal(&record)
        );
        if settled_by_claim {
            self.stop_task(agent_id, task_id);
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
            let mut resolved = self
                .ports
                .definition
                .resolve_definition(input.agent_type.as_deref(), &caller)
                .await?;
            // 1.1 调用方显式指定的模型优先：定义只在未指定时生效。推理强度是独立的运行期
            //     旋钮，覆盖模型时保留定义里的取值——调用方换的是模型，没有要求换思考配置。
            if let Some(model) = input.model.as_deref() {
                let effort = resolved
                    .model
                    .as_ref()
                    .and_then(|resolved| resolved.reasoning_effort.clone());
                let mut resolved_model =
                    self.ports.definition.resolve_model(model, &caller).await?;
                if let (Some(effort), Some(model)) = (effort, resolved_model.as_mut()) {
                    model.reasoning_effort.get_or_insert(effort);
                }
                resolved.model = resolved_model;
            }
            // 权限继承只发生在定义未声明模式的分支：调用方显式值已在工具输入层被拒绝，
            // 定义声明的模式也不能被父会话悄悄放宽或收紧。
            if input.permission_mode.is_none() && resolved.permission_mode.is_none() {
                if let Some(query) = self.ports.parent_permission_mode.as_ref() {
                    let parent_mode = query
                        .get_session_permission_mode(caller.session_id.to_string())
                        .await
                        .ok();
                    resolved.permission_mode = parent_mode.and_then(permission_mode_name);
                }
            }
            // 2. 形态判定 + 门控：被拒绝的请求不产生计划、不占槽位，也不创建会话。
            let PlannedDispatch { plan, slot } = self
                .ports
                .dispatch
                .route_and_gate(resolved, &input, &caller)
                .await?;
            let planned_agent_id = plan.agent_id.clone();
            // 3. 台账登记（`Pending`）：先登记再执行，起步失败也能在台账里找到这次尝试。
            self.ports.results.register(plan.clone()).await?;
            // 4. 按形态选执行实现；形态之外的差异都在实现里。
            let result = self.execution(plan.form).execute(plan).await;
            // 5. 槽位在 `execute` 返回后立即归还，理由见模块文档的裁决 48 一节。
            slot.release();
            // 6. 台账结算：成功按结果里的实际标识结算（继承型在分叉后换成子会话标识），失败按
            //    登记时用的计划标识结算（继承型在失败路径上会把记录迁回计划标识）。
            match &result {
                Ok(result) => self.record_success(result_agent_id(result), result).await,
                Err(error) => self.record_failure(&planned_agent_id, error).await,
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
    /// 台账按父会话定位（`{session_data_dir(caller.session_id)}/subagents/...`），因此“查不到”
    /// 既可能是没有这条记录，也可能是它属于另一个父会话。后者按契约回答 `NotOwner`——归属判定
    /// 只问“是不是登记在别的会话下”，不把别的会话的记录内容交出去。
    ///
    /// 第 2 步的认领是终止与运行报告之间的**裁决点**：置 `terminating` 与“是否已经收场”在同一个
    /// 写锁内完成，先认领的一方决定终态。此后后台监控台账会把收场写成 `Terminated`，而不是运行
    /// 报告里的 `Completed`/`Failed`（见 [`TerminationClaim`] 与 `ResultLayer::settle_background`）。
    ///
    /// 认领有明确的生效边界：`abort`/`dispose` 失败时终止没有成立，认领在返回错误之前回滚
    /// （[`SubagentResults::release_termination`]），监控台账因此仍按运行报告结算；一旦走到
    /// `stop_task`，终止意图已经落地，后面的通知失败**不**回滚认领。唯一例外是监控台账在失败
    /// 窗口内已经按认领把记录写成 `Terminated`：回滚不会改已收场的记录，这条路径会补一次任务
    /// `stop`，让登记簿与派发记录一起收场（见 `stop_task_settled_by_claim`）。
    ///
    /// 成功路径先认领、再中断、再释放，然后才写台账；台账写入失败**不把已经完成的终止变成错误**
    /// ——子代理确实已被中断，这里只记一条固定告警，并返回从台账读回的状态（读不回来时按
    /// `Terminated` 报，因为运行时的中断已经发生）。监控台账可能已经先写入了同一个终态：这次
    /// 通知按“首终态生效”被忽略，属于正常的幂等收尾。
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
            //    记录按父会话定位（`{session_data_dir(caller.session_id)}/subagents/...`），因此
            //    调用方会话同时也是查询范围；查不到时再问一次“它是不是登记在别的会话下”，
            //    把“没权限”与“不存在”分开。
            let record = match self
                .ports
                .results
                .record(&caller.session_id, agent_id)
                .await
            {
                Ok(record) => record,
                Err(AgentCoordinationError::AgentNotFound { .. })
                    if self
                        .ports
                        .results
                        .is_owned_by_another_session(&caller.session_id, agent_id)
                        .await =>
                {
                    return Err(AgentCoordinationError::NotOwner {
                        agent_id: agent_id.to_string(),
                    });
                }
                Err(error) => return Err(error),
            };
            if record.plan.caller.agent_id != caller.agent_id {
                return Err(AgentCoordinationError::NotOwner {
                    agent_id: agent_id.to_string(),
                });
            }
            // 2. 原子认领：已经收场就没有可中断的对象，幂等返回；否则置 `terminating`，此后运行报告
            //    不能再把记录结算成 `Completed`/`Failed`。
            match self
                .ports
                .results
                .claim_termination(&caller.session_id, agent_id)
                .await?
            {
                TerminationClaim::AlreadyTerminal(status) => {
                    return Ok(TerminateResult {
                        agent_id: agent_id.clone(),
                        status,
                        aborted: false,
                        disposed: false,
                    });
                }
                TerminationClaim::Claimed => {}
            }
            // 3. 先中断活动 Run、再释放实例。`abort` 是 Run 级的：实例与子会话保留，后续仍可续命。
            //
            //    这两步是“认领尚未生效”的窗口：它们失败时终止没有成立，运行仍在继续，认领必须
            //    回滚，监控台账才能按运行报告结算（见第 4 步之后的注释）。例外是监控台账在失败
            //    期间已经从运行报告醒来：认领先到，记录已被写成 `Terminated`、按设计跳过 `finish`，
            //    此时回滚不会清掉已收场的记录，任务登记簿必须在这里补 `stop`（否则永远停在
            //    `Running`，也没有第二个结算方）。
            let session_id = SessionId::from(agent_id.as_str());
            if let Err(error) = self.ports.runtime.api.abort(&session_id).await {
                self.release_claim(&caller.session_id, agent_id).await;
                self.stop_task_settled_by_claim(
                    &caller.session_id,
                    agent_id,
                    record.task_id.as_ref(),
                )
                .await;
                return Err(crate::error::agent_error(error));
            }
            if let Err(error) = self.ports.runtime.api.dispose(&session_id).await {
                self.release_claim(&caller.session_id, agent_id).await;
                self.stop_task_settled_by_claim(
                    &caller.session_id,
                    agent_id,
                    record.task_id.as_ref(),
                )
                .await;
                return Err(crate::error::agent_error(error));
            }
            // 4. 后台任务按父级来源终止；没有任务编号（同步形态）时这一步什么也不做。
            //
            //    从这一步起终止意图已经落地：任务被 `stop`、运行不再有结算的必要，认领**不再**
            //    回滚——即使后面的通知失败，监控台账也应把收场写成 `Terminated`。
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
            let status = match self
                .ports
                .results
                .record(&caller.session_id, agent_id)
                .await
            {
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
    ///
    /// 父会话一并转下去：恢复层按它定位盘上的派发台账
    /// （`{session_data_dir(parent_session)}/subagents/agent-<agent_id>.ledger.json`）。
    fn resume_stopped<'a>(
        &'a self,
        parent_session: &'a SessionId,
        agent_id: &'a AgentId,
        message: &'a str,
    ) -> BoxFuture<'a, Result<ResumeResult, AgentCoordinationError>> {
        self.ports
            .recovery
            .resume_stopped(parent_session, agent_id, message)
    }

    /// 见 [`Subagent::send_message`]：按记录现状路由，运行中排队、已收场开新一轮。
    ///
    /// 运行中的记录**不**走恢复层：那边的前置条件是“已经收场”，而且它会把台账重新打开。这里
    /// 只需要把输入交给运行时——插队队列由运行时负责在下一轮注入，台账保持 `Running`。
    ///
    /// 已收场的记录复用续命链路：它负责把台账推回 `Running`、打开既有子会话并按冻结的
    /// `AgentOptions` 提交新一轮，失败也会把记录结算回终态。
    fn send_message<'a>(
        &'a self,
        parent_session: &'a SessionId,
        agent_id: &'a AgentId,
        message: &'a str,
    ) -> BoxFuture<'a, Result<SubagentMessageResult, AgentCoordinationError>> {
        Box::pin(async move {
            let record = match self.ports.results.record(parent_session, agent_id).await {
                Ok(record) => record,
                // 内存与磁盘都没有这条记录：从未登记，或已被每会话 20 条上限淘汰。
                Err(AgentCoordinationError::AgentNotFound { .. }) => {
                    return Err(AgentCoordinationError::SessionRecordMissing {
                        agent_id: agent_id.to_string(),
                    });
                }
                Err(error) => return Err(error),
            };
            match record.status {
                // 当前 Run 还没结束：插队到下一轮，不新建任务、也不改台账状态。
                SubagentStatus::Running => {
                    let receipt = self
                        .ports
                        .runtime
                        .api
                        .run_agent(run_request(agent_id, message, &record.plan))
                        .await
                        .map_err(crate::error::agent_error)?;
                    Ok(SubagentMessageResult {
                        agent_id: agent_id.clone(),
                        status: SubagentStatus::Running,
                        queued: true,
                        submission_id: receipt.submission_id.as_str().to_owned(),
                    })
                }
                // 还没开始执行：输入没有可以排队的 Run，固定拒绝。
                SubagentStatus::Pending => Err(AgentCoordinationError::Internal {
                    detail: NOT_STARTED_DETAIL.to_owned(),
                }),
                // 已收场：开新一轮，实例还在就复用、被回收时由运行时按同一份选项重建。
                // 投递只看“受理”，不等待这一轮的终态——主代理的回合不该被成员运行阻塞。
                _ => {
                    let delivered = self
                        .ports
                        .recovery
                        .deliver(parent_session, agent_id, message)
                        .await?;
                    Ok(SubagentMessageResult {
                        agent_id: delivered.agent_id,
                        status: delivered.status,
                        queued: false,
                        submission_id: delivered.submission_id,
                    })
                }
            }
        })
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
    ///
    /// 父会话决定去哪个会话目录读盘上的那份记录（内存未命中时）。
    fn get_subagent_result<'a>(
        &'a self,
        parent_session: &'a SessionId,
        agent_id: &'a AgentId,
    ) -> BoxFuture<'a, Result<SubagentResult, AgentCoordinationError>> {
        self.ports.results.get_result(parent_session, agent_id)
    }

    /// 见 [`Subagent::wait_subagents`]：批量等待只按入参标识取快照。
    ///
    /// 所有标识都按同一个父会话定位：批量等待不跨会话聚合。
    fn wait_subagents<'a>(
        &'a self,
        parent_session: &'a SessionId,
        agent_ids: &'a [AgentId],
        timeout: Option<std::time::Duration>,
    ) -> BoxFuture<'a, Result<Vec<SubagentResult>, AgentCoordinationError>> {
        self.ports
            .results
            .wait_many(parent_session, agent_ids, timeout)
    }

    /// 见 [`Subagent::list_subagents`]：列表按父会话分组，问到哪个会话就只回哪个会话的记录。
    fn list_subagents<'a>(
        &'a self,
        parent_session: &'a SessionId,
    ) -> BoxFuture<'a, Result<Vec<SubagentTask>, AgentCoordinationError>> {
        self.ports.results.list(parent_session)
    }
}
