//! 后台执行：登记任务、提交运行后立即返回，由任务运行时跟踪结果。
//!
//! 后台形态与同步形态的差别只有两处：**等不等**与**记不记账**。子会话参数、运行选项与提示词
//! 完全一致（建会话也直接复用 `execute_sync::create_child_session`），后台在
//! `run_agent` 受理后立刻返回 [`BackgroundResult`]，父级不必等子代理终态。
//!
//! # 步骤（顺序固定）
//!
//! 1. **任务运行时不可用 → 降级同步**：用同一份运行时/会话服务临时构造 [`SyncExecution`] 并
//!    原样返回它的结果。这是本层**唯一**的降级点，依据是 [`TaskRuntimePort::is_available`]；
//!    降级结果里的 `actual_form` 仍是 `Sync`，调用方据此区分形态。
//! 2. 建子会话：与同步形态同一个函数、同一组参数、同一套错误映射；返回的子会话标识被绑定下来，
//!    后续 `run_agent` 直接用这个值，不再从计划重新推导。
//! 3. 登记任务：`kind = LocalAgent`、`root_session_id = 父会话`、
//!    `owner_session_id = 计划里的子代理标识`（本次派发的子会话）、
//!    `parent_session_id = Some(父会话)`。
//!
//!    可用性检查已经放行，此后端口再报 [`TaskError::Unavailable`] **不再降级**（裁决 37）：
//!    降级会重走一遍建会话，与已经建好的同标识会话撞成 `AlreadyExists`，把“端口反悔”这个真实
//!    故障伪装成调用方 bug。这里记一条固定 WARN，并以 [`AgentCoordinationError::Task`] 报出，
//!    `detail` 固定为 `"the task runtime refused a registration it had reported as available"`。
//!    其余任务错误按 `crate::error::task_error` 映射——配额、入参与并发冲突都是真实失败。
//! 4. [`TaskRuntimePort::mark_running`]：只是状态推进，快照仅用于诊断，本层不落盘。推进失败
//!    **不改写结果**：任务可能已被父级终止或已随进程重启消失，子代理照常运行，只是不再期待
//!    任务通知（见 `mark_running_or_warn`）。
//! 5. [`TaskRuntimePort::output_ref`]：把运行时给出的输出位置转发进结果。失败时先按第 7 步的
//!    “起步失败”结算已登记的任务，再返回错误；其中 `Unavailable` 同样按真实失败报出（`detail`
//!    固定为 `"the task runtime reported itself unavailable after the task was registered"`），
//!    不降级（裁决 39）——任务不能悬着，也不能借降级重来。
//! 6. 提交运行：`interactive = Some(false)`，后台运行没有实时应答的接收方。受理之后立刻把回执里的
//!    `submission_id` 写回台账（[`crate::subagent::SubagentResults::attach_submission`]）：此后列表
//!    与查询看到的是"这次尝试提交成了哪一条"，续命也按同一标识对齐运行时。写台账失败只记 WARN，
//!    不改写派发结果。
//! 7. 立即返回 [`DispatchResult::Background`]，**不等待** `wait_submission`。
//!
//! # 已建子会话不会随失败消失
//!
//! 第 2 步之后，子会话已经真实存在。之后的任何失败——登记被拒、输出引用拿不到、运行提交
//! 失败——都**不删除**它：回滚属于会话生命周期（后续任务）的职责，本层只能把真实错误报出去。
//! 因此这些失败路径上除错误之外还会留下一个空会话，这是有意的取舍，不是遗漏。
//!
//! # 为什么 `interactive = Some(false)`
//!
//! 后台子代理的工具审批没有界面接收方。`None` 与 `Some(true)` 都会被运行时按交互式处理，
//! 那是“有人在看”的错误前提：审批请求会等一个永远不会来的答复。显式声明非交互，让运行时
//! 按“无应答方”处理（拒绝高风险操作），与设计里“后台无界面 = ask 绑定无应答方 → 拒绝”一致。
//!
//! # 起步失败与结算
//!
//! [`TaskRuntimePort::finish`] 只在“任务已登记、但运行没能提交”时调用一次，状态固定
//! [`TaskTerminalStatus::Failed`]、摘要固定 `"start failed"`：父级能从任务台账看到这次尝试
//! 失败，而不是永远停在 `Running`。结算本身失败只记日志——运行时不接受结算时，任务已经不在
//! 本层能控制的范围里。
//!
//! # 失败约定
//!
//! 上游错误仍走 `crate::error` 的唯一翻译点：会话创建、任务登记与运行提交各自映射，`detail`
//! 是上游原文，按 `crate::error` 的模块规则只留在进程内错误对象里。唯一不从上游原样取的
//! `detail` 是“端口反悔”那两处固定文案：它们是本层对故障的定性，不是上游给出的原因。
//!
//! # 本层没有落点的计划字段
//!
//! [`DispatchPlan::max_turns`] 与 [`DispatchPlan::isolation`] 在后台执行里同样**被忽略**：
//! [`RunAgentRequest`] 与 [`AgentOptions`] 都没有对应字段。轮次上限与隔离工作区由后续任务
//! 各自补齐，调用方不要假设后台路径已经限制轮次或建立隔离。

use std::sync::Arc;

use agent_coordination_contracts::AgentCoordinationError;
use agent_coordination_contracts::ports::{
    OutputRef, TaskError, TaskHandle, TaskKind, TaskRegistration, TaskRuntimePort,
    TaskTerminalResult, TaskTerminalStatus,
};
use agent_coordination_contracts::subagent::{
    BackgroundResult, BoxFuture, DispatchResult, ResultOwner,
};
use agent_runtime_contracts::execution_and_scheduling::{
    AgentOptions, Prompt, RunAgentRequest, SubmissionId,
};
use agent_runtime_contracts::services::execution_and_scheduling::AgentRuntimeService;
use context_management_contracts::session::service::SessionService;
use core_contracts::SessionId;

use crate::subagent::execute_sync::{
    SubagentExecution, SyncExecution, agent_options, create_child_session, record_submission,
};
use crate::subagent::result::SubagentResults;
use crate::subagent::types::DispatchPlan;

/// 起步失败时的固定结算摘要：父级据此在任务台账里区分“没跑起来”和“跑完失败”。
const START_FAILED_SUMMARY: &str = "start failed";

/// 登记被其声称可用的端口拒绝时的固定 `detail`，与同一条 WARN 正文一致。
const REFUSED_REGISTRATION_DETAIL: &str =
    "the task runtime refused a registration it had reported as available";

/// 取输出引用时端口报不可用的固定 `detail`，与同一条 WARN 正文一致。
const REFUSED_OUTPUT_REF_DETAIL: &str =
    "the task runtime reported itself unavailable after the task was registered";

/// 后台执行：登记任务 → 提交运行 → 立即返回。
///
/// 三个上游依赖以 `Arc` 共享：运行时与会话服务不是 `Clone`（槽里是 `Box<dyn …Api>`），任务
/// 运行时是端口对象，装配方在 `apply` 时取一次、之后每次派发复用。构造一次即可复用任意多次
/// 派发，本结构内部无可变状态。
pub struct BackgroundExecution {
    /// 代理运行时服务：受理后台输入。
    runtime: Arc<AgentRuntimeService>,
    /// 会话服务：为子代理建立子会话；不可用时降级同步还要复用它。
    session: Arc<SessionService>,
    /// 任务运行时端口：登记、推进、取输出与结算后台任务。
    task_runtime: Arc<dyn TaskRuntimePort>,
    /// 结果层：把这次运行的 submission 标识写回台账（降级同步时交给临时构造的同步执行）。
    results: Arc<dyn SubagentResults>,
}

impl BackgroundExecution {
    /// 用运行时、会话服务、任务运行时端口与结果层构造后台执行。
    ///
    /// 装配方在 `apply` 时把上游服务包进 `Arc`、把任务运行时端口（当前一直是不可用桩）与结果层
    /// 一并交给这里；测试按同样的形状包装替身。
    pub fn new(
        runtime: Arc<AgentRuntimeService>,
        session: Arc<SessionService>,
        task_runtime: Arc<dyn TaskRuntimePort>,
        results: Arc<dyn SubagentResults>,
    ) -> Self {
        Self {
            runtime,
            session,
            task_runtime,
            results,
        }
    }

    /// 降级同步：用同一份上游服务临时构造 [`SyncExecution`] 并返回它的结果。
    ///
    /// 只在 [`TaskRuntimePort::is_available`] 说“不可用”时调用：构造只复制 `Arc`，没有额外
    /// 状态；走的是完整的同步路径（建会话 → 提交 → 等待终态），因此结果里的 `actual_form`
    /// 天然是 `Sync`。
    async fn degrade_to_sync(
        &self,
        plan: DispatchPlan,
    ) -> Result<DispatchResult, AgentCoordinationError> {
        SyncExecution::new(
            Arc::clone(&self.runtime),
            Arc::clone(&self.session),
            Arc::clone(&self.results),
        )
        .execute(plan)
        .await
    }
}

impl SubagentExecution for BackgroundExecution {
    /// 见 [`SubagentExecution::execute`] 与模块文档的步骤说明。
    fn execute<'a>(
        &'a self,
        plan: DispatchPlan,
    ) -> BoxFuture<'a, Result<DispatchResult, AgentCoordinationError>> {
        Box::pin(async move {
            // 1. 没有任务运行时就没有后台：直接按同步执行，不登记任何任务。
            if !self.task_runtime.is_available() {
                return self.degrade_to_sync(plan).await;
            }

            // 2. 子会话与同步形态同参数；标识绑定下来，后文不再从计划重新推导。
            let session_id = create_child_session(&self.session, &plan).await?;

            // 3. 登记任务：一次尝试登记一次，句柄用于后续推进、取输出与结算。
            let handle = match self
                .task_runtime
                .register(registration(&plan, session_id.clone()))
            {
                Ok(handle) => handle,
                // 可用性检查已经放行，登记才反悔：按真实失败报出，不回退同步（裁决 37）。
                Err(TaskError::Unavailable) => {
                    tracing::warn!(
                        "the task runtime refused a registration it had reported as available"
                    );
                    return Err(AgentCoordinationError::Task {
                        detail: REFUSED_REGISTRATION_DETAIL.to_owned(),
                    });
                }
                Err(error) => return Err(crate::error::task_error(error)),
            };

            // 4. 推进到运行中：快照只用于诊断，推进失败不阻断执行。
            mark_running_or_warn(self.task_runtime.as_ref(), &handle);

            // 5. 输出位置：拿不到就先结算，再把上游错误翻译出来。
            let output = output_ref_or_settle(self.task_runtime.as_ref(), &handle)?;

            // 6. 提交运行：非交互，后台没有实时应答的接收方。
            let submission = match run_background(
                &self.runtime,
                &plan,
                session_id,
                agent_options(&plan),
            )
            .await
            {
                Ok(submission) => submission,
                Err(error) => {
                    settle(self.task_runtime.as_ref(), &handle);
                    return Err(error);
                }
            };
            // 受理之后立刻把提交标识写回台账：后台记录此后既能按标识对齐运行时，也能被查询看到。
            record_submission(self.results.as_ref(), &plan, &submission).await;

            // 7. 受理即返回：父级继续工作，结果由任务运行时落盘。
            Ok(DispatchResult::Background(BackgroundResult {
                agent_id: plan.agent_id.clone(),
                description: plan.input.description.clone(),
                task_prompt: plan.input.task_prompt.clone(),
                output_path: output.path,
                result_owner: ResultOwner::Parent,
                task_id: handle.task_id,
            }))
        })
    }
}

/// 后台与继承型共用的登记上下文：两者登记的是同一种任务，只差“拥有者会话”的取值。
///
/// - `root_session_id` 取父会话：任务清理与配额统计按用户直接面对的会话汇总；
/// - `owner_session_id` 由调用方给出，且必须是一个**真实存在**的会话：后台取计划里的子代理标识
///   （第 2 步刚建好的子会话），继承型取分叉出来的子会话标识（裁决 40）——注册表不能指向一个
///   从未被创建的会话；
/// - `parent_session_id` 取父会话：主会话直接派发时它与 `root_session_id` 相同，嵌套派发时
///   仍然是直接父会话。
pub(crate) fn registration(plan: &DispatchPlan, owner_session_id: SessionId) -> TaskRegistration {
    TaskRegistration {
        kind: TaskKind::LocalAgent,
        description: plan.input.description.clone(),
        root_session_id: plan.parent_session_id.clone(),
        owner_session_id,
        parent_session_id: Some(plan.parent_session_id.clone()),
    }
}

/// 提交一次后台运行：不等待终态，返回这次受理的 submission 标识。
///
/// 后台与继承型共用：两者只差子会话标识与代理身份（继承型的身份来自分叉出来的会话），提示词、
/// 插队语义与交互式语义完全一致。`steer = None` 让运行时按缺省排队规则处理。提交标识由调用方
/// 写回台账（`record_submission`），本函数只把它交出去。
pub(crate) async fn run_background(
    runtime: &AgentRuntimeService,
    plan: &DispatchPlan,
    session_id: SessionId,
    agent_options: AgentOptions,
) -> Result<SubmissionId, AgentCoordinationError> {
    runtime
        .api
        .run_agent(RunAgentRequest {
            session_id,
            prompt: Prompt::text(plan.input.task_prompt.clone()),
            agent_options,
            steer: None,
            // 后台没有界面接收方：审批按无应答处理，而不是假装有人会答复。
            interactive: Some(false),
        })
        .await
        .map(|receipt| receipt.submission_id)
        .map_err(crate::error::agent_error)
}

/// 把已登记的任务推进到运行中；失败只记一条固定告警，不阻断执行。
///
/// 推进失败意味着任务可能已被父级终止或已随进程重启消失：子代理照常运行，只是不再期待任务
/// 通知，因此这里不把错误抛给调用方。后台与继承型共用同一个入口，文案只此一处。
pub(crate) fn mark_running_or_warn(task_runtime: &dyn TaskRuntimePort, handle: &TaskHandle) {
    if task_runtime.mark_running(handle).is_err() {
        tracing::warn!("the registered task could not be marked as running");
    }
}

/// 取已登记任务的输出引用，供两种后台形态使用。
///
/// 失败时先按起步失败结算，再返回错误：拿不到输出位置等于这次尝试没法交付结果，不该让任务停在
/// `Running`。`Unavailable` 是端口在登记之后反悔（裁决 39），按任务侧真实失败报出，不降级；
/// 其余任务错误走 `crate::error` 的统一映射。
pub(crate) fn output_ref_or_settle(
    task_runtime: &dyn TaskRuntimePort,
    handle: &TaskHandle,
) -> Result<OutputRef, AgentCoordinationError> {
    match task_runtime.output_ref(handle) {
        Ok(output) => Ok(output),
        Err(TaskError::Unavailable) => {
            tracing::warn!(
                "the task runtime reported itself unavailable after the task was registered"
            );
            settle(task_runtime, handle);
            Err(AgentCoordinationError::Task {
                detail: REFUSED_OUTPUT_REF_DETAIL.to_owned(),
            })
        }
        Err(error) => {
            settle(task_runtime, handle);
            Err(crate::error::task_error(error))
        }
    }
}

/// 按起步失败的固定终态结算一次，结算失败只记日志。
///
/// 后台与继承型共用：两个形态的“已登记但没跑起来”是同一件事，台账里也该是同一个终态。结算
/// 失败说明任务已不在本层能控制的范围（被并发终止、运行时已退出），日志是唯一还能做的事。
pub(crate) fn settle(task_runtime: &dyn TaskRuntimePort, handle: &TaskHandle) {
    let result = TaskTerminalResult {
        status: TaskTerminalStatus::Failed,
        summary: Some(START_FAILED_SUMMARY.to_owned()),
        usage: None,
    };
    if task_runtime.finish(handle, result).is_err() {
        tracing::warn!("the failed background task could not be settled");
    }
}
