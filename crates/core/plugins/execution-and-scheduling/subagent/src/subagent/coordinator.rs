//! 协调器：各层对外的聚合入口，串起定义解析、派发门控、按形态执行、槽位归还与台账结算。
//!
//! 协调器自己不持有可变状态：台账在门控里，运行状态在运行时里，任务状态在任务端口里。它只按
//! 固定顺序调用上游，因此装配方可以把任意一层换成替身而不改调用方；顺序与跨层裁决见
//! [`crate::subagent`] 的模块文档。
//!
//! # 终止与投递
//!
//! 终止与投递也收在这里：两者都按台账现状路由——终止先做原子认领，再中断活动 Run、释放实例并
//! 结算终态；投递按记录状态在“排队到下一轮”与“复用续命链路”之间选择，`Pending` 的记录固定拒绝。
//! 逐步约定写在方法文档上，讲的是同一条台账事实。

use std::{sync::Arc, time::Instant};

use agent_runtime_contracts::execution_and_scheduling::{Prompt, RunAgentRequest};
use agent_runtime_contracts::services::execution_and_scheduling::AgentRuntimeService;
use core_contracts::{AgentId, SessionId};
use permission_contracts::QuerySessionPermissionMode;
use subagent_contracts::SubagentError;
use subagent_contracts::ports::{CancelOrigin, TaskId, TaskRuntimePort};
use subagent_contracts::subagent::{
    BoxFuture, CallerContext, DispatchInput, DispatchResult, RecoveryCandidate,
    RecoveryPipelineResult, ResumeResult, Subagent, SubagentForm, SubagentMessageResult,
    SubagentResult, SubagentStatus, SubagentTask, TerminateResult,
};

use super::definition::SubagentDefinition;
use super::dispatch::{PlannedDispatch, SubagentDispatch};
use super::execution::SubagentExecution;
use super::execution::options::agent_options;
use super::recovery::SubagentRecovery;
use super::result::{SubagentResults, TerminationClaim};
use super::types::DispatchPlan;
use super::{NOT_STARTED_DETAIL, TERMINATED_BY_CALLER};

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

/// 派发在计划铸造之前被拒绝时的告警：此时还没有 `agent_id`，用调用方会话与请求的定义名定位。
///
/// 拒绝原因只记稳定 `code()`，不带上游自由文本；日志落在子代理模块的专属 target 上。
fn warn_dispatch_rejected(caller: &CallerContext, input: &DispatchInput, error: &SubagentError) {
    agent_telemetry::event!(
        Warn,
        "the subagent dispatch was rejected",
        session_id = &caller.session_id,
    );
    tracing::warn!(
        target: crate::LOG_TARGET,
        caller_session = %caller.session_id,
        agent_type = input.agent_type.as_deref().unwrap_or_default(),
        code = error.code(),
        "the subagent dispatch was rejected"
    );
}

/// 一次派发结果的终态描述：同步形态返回即终态，异步形态只代表受理完成。
fn dispatch_outcome(result: &DispatchResult) -> &'static str {
    match result {
        DispatchResult::Sync(_) => "completed",
        DispatchResult::Background(_)
        | DispatchResult::Inherited(_)
        | DispatchResult::SilentFork(_) => "accepted",
    }
}

/// 权限服务返回的公开模式名 → 派发计划内部的 `snake_case` 模式名。
///
/// 不认识的名称不猜：返回 `None`，让子会话保持既有默认模式回退。
fn permission_mode_name(mode: String) -> Option<String> {
    match mode.as_str() {
        "default" | "plan" | "acceptEdits" | "dontAsk" | "bypassPermissions" | "auto" => Some(mode),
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
            agent_telemetry::event!(
                Warn,
                "the successful dispatch could not be settled in the dispatch ledger",
            );
            tracing::warn!(
                target: crate::LOG_TARGET,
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
    async fn record_failure(&self, agent_id: &AgentId, error: &SubagentError) {
        let status = if matches!(error, SubagentError::Cancelled) {
            SubagentStatus::Terminated
        } else {
            SubagentStatus::Failed
        };
        let results = self.ports.results.as_ref();
        // 先分类、后终态（设计 D6）：盘上不会出现“Failed 但没有分类”的中间态。
        if let Err(settle) = results.classify_failure(agent_id, Some(error.code())).await {
            agent_telemetry::event!(
                Warn,
                "the failed dispatch could not be classified in the dispatch ledger",
            );
            tracing::warn!(
                target: crate::LOG_TARGET,
                agent_id = %agent_id,
                code = settle.code(),
                "the failed dispatch could not be classified in the dispatch ledger"
            );
        }
        if let Err(settle) = results.notify_terminal(agent_id, status, None).await {
            agent_telemetry::event!(
                Warn,
                "the failed dispatch could not be settled in the dispatch ledger",
            );
            tracing::warn!(
                target: crate::LOG_TARGET,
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
            agent_telemetry::event!(
                Warn,
                "the task of the terminated subagent could not be stopped",
            );
            tracing::warn!(
                target: crate::LOG_TARGET,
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
            agent_telemetry::event!(
                Warn,
                "the termination claim could not be released after a failed termination",
            );
            tracing::warn!(
                target: crate::LOG_TARGET,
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
    /// 受理与终态各记一条生命周期日志，早期拒绝与执行失败记告警，全部写入
    /// `logs/subagent.log`（target 见 [`crate::LOG_TARGET`]）。
    fn dispatch<'a>(
        &'a self,
        input: DispatchInput,
        caller: CallerContext,
    ) -> BoxFuture<'a, Result<DispatchResult, SubagentError>> {
        Box::pin(async move {
            let started = Instant::now();
            // 1. 定义解析：请求里的 `agent_type` 决定系统提示、工具策略、模型与权限模式。
            //    拒绝发生在计划铸造之前：还没有 `agent_id` 可记，告警按调用方上下文定位。
            let mut resolved = match self
                .ports
                .definition
                .resolve_definition(input.agent_type.as_deref(), &caller)
                .await
            {
                Ok(resolved) => resolved,
                Err(error) => {
                    warn_dispatch_rejected(&caller, &input, &error);
                    return Err(error);
                }
            };
            // 1.1 调用方显式指定的模型优先：定义只在未指定时生效。推理强度是独立的运行期
            //     旋钮，覆盖模型时保留定义里的取值——调用方换的是模型，没有要求换思考配置。
            if let Some(model) = input.model.as_deref() {
                let effort = resolved
                    .presenter
                    .model
                    .as_ref()
                    .and_then(|resolved| resolved.reasoning_effort.clone());
                let mut resolved_model =
                    match self.ports.definition.resolve_model(model, &caller).await {
                        Ok(resolved_model) => resolved_model,
                        Err(error) => {
                            warn_dispatch_rejected(&caller, &input, &error);
                            return Err(error);
                        }
                    };
                if let (Some(effort), Some(model)) = (effort, resolved_model.as_mut()) {
                    model.reasoning_effort.get_or_insert(effort);
                }
                resolved.presenter.model = resolved_model;
            }
            // 权限继承只发生在定义未声明模式的分支：调用方显式值已在工具输入层被拒绝，
            // 定义声明的模式也不能被父会话悄悄放宽或收紧。
            if input.permission_mode.is_none() && resolved.presenter.permission_mode.is_none() {
                if let Some(query) = self.ports.parent_permission_mode.as_ref() {
                    let parent_mode = query
                        .get_session_permission_mode(caller.session_id.to_string())
                        .await
                        .ok();
                    resolved.presenter.permission_mode = parent_mode.and_then(permission_mode_name);
                }
            }
            // 2. 形态判定 + 门控：被拒绝的请求不产生计划、不占槽位，也不创建会话。
            let PlannedDispatch { plan, slot } = match self
                .ports
                .dispatch
                .route_and_gate(resolved, &input, &caller)
                .await
            {
                Ok(planned) => planned,
                Err(error) => {
                    warn_dispatch_rejected(&caller, &input, &error);
                    return Err(error);
                }
            };
            let planned_agent_id = plan.agent_id.clone();
            // 3. 台账登记（`Pending`）：先登记再执行，起步失败也能在台账里找到这次尝试。
            //    登记失败时计划已存在，告警带上 `agent_id`，槽位由 `Drop` 兜底归还。
            if let Err(error) = self.ports.results.register(plan.clone()).await {
                agent_telemetry::event!(
                    Warn,
                    "the subagent dispatch could not be registered in the ledger",
                );
                tracing::warn!(
                    target: crate::LOG_TARGET,
                    agent_id = %plan.agent_id,
                    parent_session = %plan.caller.session_id,
                    definition = %plan.definition_name,
                    code = error.code(),
                    "the subagent dispatch could not be registered in the ledger"
                );
                return Err(error);
            }
            // 受理即记一条生命周期日志：`agent_id`、定义名与形态在这里对齐，此后按
            // `agent_id` 就能在 `logs/subagent.log` 里串起这次派发的全部诊断。
            let definition_name = plan.definition_name.clone();
            let form = plan.form;
            agent_telemetry::event!(Info, "the subagent dispatch was accepted");
            tracing::info!(
                target: crate::LOG_TARGET,
                agent_id = %plan.agent_id,
                parent_session = %plan.caller.session_id,
                definition = %definition_name,
                form = ?form,
                depth = plan.depth,
                "the subagent dispatch was accepted"
            );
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
            // 7. 原样返回执行结果（包括错误）；返回前补终态日志。同步形态至此是完整生命
            //    周期；后台与两种 fork 的返回只是受理，终态由任务侧结算时另行落日志。
            let duration_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
            match &result {
                Ok(result) => {
                    agent_telemetry::event!(Info, "the subagent dispatch finished");
                    tracing::info!(
                        target: crate::LOG_TARGET,
                        agent_id = %result_agent_id(result),
                        definition = %definition_name,
                        form = ?form,
                        outcome = dispatch_outcome(result),
                        duration_ms,
                        "the subagent dispatch finished"
                    )
                }
                Err(error) => {
                    agent_telemetry::event!(Warn, "the subagent dispatch failed");
                    tracing::warn!(
                        target: crate::LOG_TARGET,
                        agent_id = %planned_agent_id,
                        definition = %definition_name,
                        form = ?form,
                        code = error.code(),
                        duration_ms,
                        "the subagent dispatch failed"
                    )
                }
            }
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
    /// 写锁内完成，先认领的一方决定终态。此后在途 activation 表会把收场写成 `Terminated`，而不是运行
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
    ) -> BoxFuture<'a, Result<TerminateResult, SubagentError>> {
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
                Err(SubagentError::AgentNotFound { .. })
                    if self
                        .ports
                        .results
                        .is_owned_by_another_session(&caller.session_id, agent_id)
                        .await =>
                {
                    return Err(SubagentError::NotOwner {
                        agent_id: agent_id.to_string(),
                    });
                }
                Err(error) => return Err(error),
            };
            if record.plan.caller.agent_id != caller.agent_id {
                return Err(SubagentError::NotOwner {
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
                let error = crate::error::agent_error(error);
                agent_telemetry::event!(
                    Warn,
                    "the active run could not be aborted while terminating the subagent",
                );
                tracing::warn!(
                    target: crate::LOG_TARGET,
                    agent_id = %agent_id,
                    code = error.code(),
                    "the active run could not be aborted while terminating the subagent"
                );
                self.release_claim(&caller.session_id, agent_id).await;
                self.stop_task_settled_by_claim(
                    &caller.session_id,
                    agent_id,
                    record.task_id.as_ref(),
                )
                .await;
                return Err(error);
            }
            if let Err(error) = self.ports.runtime.api.dispose(&session_id).await {
                let error = crate::error::agent_error(error);
                agent_telemetry::event!(
                    Warn,
                    "the agent instance could not be disposed while terminating the subagent",
                );
                tracing::warn!(
                    target: crate::LOG_TARGET,
                    agent_id = %agent_id,
                    code = error.code(),
                    "the agent instance could not be disposed while terminating the subagent"
                );
                self.release_claim(&caller.session_id, agent_id).await;
                self.stop_task_settled_by_claim(
                    &caller.session_id,
                    agent_id,
                    record.task_id.as_ref(),
                )
                .await;
                return Err(error);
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
                agent_telemetry::event!(
                    Warn,
                    "the terminated subagent could not be settled in the dispatch ledger",
                );
                tracing::warn!(
                    target: crate::LOG_TARGET,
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
                    agent_telemetry::event!(
                        Warn,
                        "the terminated subagent could not be read back from the dispatch ledger",
                    );
                    tracing::warn!(
                        target: crate::LOG_TARGET,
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
    ) -> BoxFuture<'a, Result<ResumeResult, SubagentError>> {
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
    ) -> BoxFuture<'a, Result<SubagentMessageResult, SubagentError>> {
        Box::pin(async move {
            let record = match self.ports.results.record(parent_session, agent_id).await {
                Ok(record) => record,
                // 内存与磁盘都没有这条记录：从未登记，或已被每会话 20 条上限淘汰。
                Err(SubagentError::AgentNotFound { .. }) => {
                    return Err(SubagentError::SessionRecordMissing {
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
                SubagentStatus::Pending => Err(SubagentError::Internal {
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
    ) -> BoxFuture<'a, Result<Vec<RecoveryCandidate>, SubagentError>> {
        self.ports.recovery.candidates(parent_session)
    }

    /// 见 [`Subagent::batch_recover`]：批量恢复是恢复层的职责。
    fn batch_recover<'a>(
        &'a self,
        parent_session: &'a SessionId,
        agent_ids: &'a [AgentId],
    ) -> BoxFuture<'a, Result<RecoveryPipelineResult, SubagentError>> {
        self.ports.recovery.batch_recover(parent_session, agent_ids)
    }

    /// 见 [`Subagent::get_subagent_result`]：结果视图由结果层投影。
    ///
    /// 父会话决定去哪个会话目录读盘上的那份记录（内存未命中时）。
    fn get_subagent_result<'a>(
        &'a self,
        parent_session: &'a SessionId,
        agent_id: &'a AgentId,
    ) -> BoxFuture<'a, Result<SubagentResult, SubagentError>> {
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
    ) -> BoxFuture<'a, Result<Vec<SubagentResult>, SubagentError>> {
        self.ports
            .results
            .wait_many(parent_session, agent_ids, timeout)
    }

    /// 见 [`Subagent::list_subagents`]：列表按父会话分组，问到哪个会话就只回哪个会话的记录。
    fn list_subagents<'a>(
        &'a self,
        parent_session: &'a SessionId,
    ) -> BoxFuture<'a, Result<Vec<SubagentTask>, SubagentError>> {
        self.ports.results.list(parent_session)
    }
}
