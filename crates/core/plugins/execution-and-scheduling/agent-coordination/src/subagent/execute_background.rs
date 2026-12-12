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
//!
//! **2.1 元数据落盘**：把这次派发的元数据落到父会话的 `subagents/agent-<id>.meta.json`（与同步形态同一个
//! [`record_metadata`](crate::subagent::metadata_store::record_metadata)）——子会话已经存在，元数据
//! 与它一一对应；写失败只记 WARN，不改写派发结果。
//!
//! 3. 登记任务：`kind = LocalAgent`、`description = 任务描述`、
//!    `owner_session_id = 父会话`（登记簿的 `owner`，按设计 §7.3 的口径是父/leader 会话）、
//!    `parent_session_id = Some(父会话)`、`root_session_id = 父会话`（只作诊断）、
//!    `tool_call` 取计划里的工具调用（工具入口带调用编号与轮次）、`attributes` 带子代理类型与
//!    父代理标识。
//!
//!    可用性检查已经放行，此后端口再报 [`TaskError::Unavailable`] **不再降级**（裁决 37）：
//!    降级会重走一遍建会话，与已经建好的同标识会话撞成 `AlreadyExists`，把“端口反悔”这个真实
//!    故障伪装成调用方 bug。这里记一条固定 WARN，并以 [`AgentCoordinationError::Task`] 报出，
//!    `detail` 固定为 `"the task runtime refused a registration it had reported as available"`。
//!    其余任务错误按 `crate::error::task_error` 映射——配额、入参与并发冲突都是真实失败。
//! 4. **取登记回执里的输出位置**：登记簿在启动闭包里创建输出文件，位置随回执一并给出，因此这里
//!    不再单独调用取输出的方法。后台结果的输出字段是必填的（[`BackgroundResult::output_path`]），
//!    回执没有输出即这次尝试没法交付结果：先按第 6 步的“起步失败”结算已登记的任务，再报出
//!    `detail` 固定为 `"the task runtime registered a background task without an output file"` 的
//!    任务错误，不降级（裁决 39）——任务不能悬着，也不能借降级重来。
//! 5. 提交运行：交互式语义取自进程的启动上下文，运行请求不携带它。受理之后立刻把回执里的
//!    `submission_id` 写回台账（[`crate::subagent::SubagentResults::attach_submission`]）：此后列表
//!    与查询看到的是"这次尝试提交成了哪一条"，续命也按同一标识对齐运行时。写台账失败只记 WARN，
//!    不改写派发结果。
//! 6. **交给后台监控台账**：受理成功后调
//!    [`BackgroundLedger::track`](crate::subagent::BackgroundLedger::track)，由监控任务等待终态、
//!    按运行报告结算任务与派发记录。这一步失败（台账已随代次退出关闭）只记 WARN，不改写派发
//!    结果：运行已经受理，写不进监控不该把一次成功受理报成失败。
//! 7. 立即返回 [`DispatchResult::Background`]，**不等待** `wait_submission`。
//!
//! # 已建子会话不会随失败消失
//!
//! 第 2 步之后，子会话已经真实存在。之后的任何失败——登记被拒、回执没有输出位置、运行提交
//! 失败——都**不删除**它：回滚属于会话生命周期（后续任务）的职责，本层只能把真实错误报出去。
//! 因此这些失败路径上除错误之外还会留下一个空会话，这是有意的取舍，不是遗漏。
//!
//! # 交互式语义
//!
//! 一次性的 CLI 运行没有可以实时答复的用户，这一事实属于进程的启动方式，由宿主发布为
//! `LaunchContextService`，运行时写入每个实例的上下文与快照。本层提交运行时不再逐次声明，
//! 后台与同步派发因此跟随同一进程的启动方式。
//!
//! # 起步失败与结算
//!
//! [`TaskRuntimePort::finish`] 只在“任务已登记、但运行没能提交”时调用一次，状态固定
//! [`TaskTerminalStatus::Failed`]、摘要固定 `"start failed"`：父级能从任务台账看到这次尝试
//! 失败，而不是永远停在 `Running`。结算本身失败只记日志——运行时不接受结算时，任务已经不在
//! 本层能控制的范围里。
//!
//! # 受理之后的结算归后台监控台账
//!
//! 受理成功之后本层就返回了：等待终态、按报告结算任务与派发记录是
//! [`BackgroundLedger`] 的职责。本层只把这次运行的凭据（任务句柄、提交标识、代理与会话标识）
//! 交给它，不保留任何等待状态。
//!
//! # 失败约定
//!
//! 上游错误仍走 `crate::error` 的唯一翻译点：会话创建、任务登记与运行提交各自映射，`detail`
//! 是上游原文，按 `crate::error` 的模块规则只留在进程内错误对象里。唯一不从上游原样取的
//! `detail` 是“端口反悔”与“回执没有输出”那两处固定文案：它们是本层对故障的定性，不是上游
//! 给出的原因。
//!
//! # 本层没有落点的计划字段
//!
//! [`DispatchPlan::max_turns`] 与 [`DispatchPlan::isolation`] 在后台执行里同样**被忽略**：
//! [`RunAgentRequest`] 与 [`AgentOptions`] 都没有对应字段。轮次上限与隔离工作区由后续任务
//! 各自补齐，调用方不要假设后台路径已经限制轮次或建立隔离。

use std::sync::Arc;

use agent_coordination_contracts::AgentCoordinationError;
use agent_coordination_contracts::ports::{
    TaskError, TaskHandle, TaskKind, TaskRegistration, TaskRuntimePort, TaskTerminalResult,
    TaskTerminalStatus,
};
use agent_coordination_contracts::subagent::{
    BackgroundResult, BoxFuture, DispatchResult, ResultOwner, SubagentMetadataStore,
};
use agent_runtime_contracts::execution_and_scheduling::{
    AgentOptions, Prompt, RunAgentRequest, SubmissionId,
};
use agent_runtime_contracts::services::execution_and_scheduling::AgentRuntimeService;
use context_management_contracts::session::service::SessionService;
use core_contracts::SessionId;

use crate::subagent::background_ledger::BackgroundLedger;
use crate::subagent::execute_sync::{
    SubagentExecution, SyncExecution, create_child_session, record_submission,
};
use crate::subagent::metadata_store::record_metadata;
use crate::subagent::result::SubagentResults;
use crate::subagent::run_options::agent_options;
use crate::subagent::types::DispatchPlan;

/// 起步失败时的固定结算摘要：父级据此在任务台账里区分“没跑起来”和“跑完失败”。
const START_FAILED_SUMMARY: &str = "start failed";

/// 登记被其声称可用的端口拒绝时的固定 `detail`，与同一条 WARN 正文一致。
const REFUSED_REGISTRATION_DETAIL: &str =
    "the task runtime refused a registration it had reported as available";

/// 登记回执没有输出位置时的固定 `detail`，与同一条 WARN 正文一致。
const NO_OUTPUT_DETAIL: &str =
    "the task runtime registered a background task without an output file";

/// 任务事件里标识子代理类型的属性键。
///
/// 值取解析后的定义名：请求没声明 `agent_type` 时是内置的 `general-purpose`，因此键总是有值。
/// 事件属性由登记簿原样展平，模型侧通知文本（`agent-runtime` 的 `task_notification`）与对外
/// 事件载荷都按这个字面量读取，改键名要同时改那两处。
const AGENT_TYPE_ATTRIBUTE: &str = "agent_type";

/// 任务事件里标识父代理的属性键。
///
/// 只有 `task.started` 在 SDK 里声明了这个字段，因此公开投影会把它从其余 `task.*` 事件上剥掉
/// （见 `bootstrap` 的 `STARTED_ONLY_ATTRIBUTES`）；值取派发方自己的代理标识，派发层固定写入。
const PARENT_AGENT_ID_ATTRIBUTE: &str = "parent_agent_id";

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
    /// 任务运行时端口：登记、回报进度、结算与终止后台任务。
    task_runtime: Arc<dyn TaskRuntimePort>,
    /// 结果层：把这次运行的 submission 标识写回台账（降级同步时交给临时构造的同步执行）。
    results: Arc<dyn SubagentResults>,
    /// 后台监控台账：受理成功后由它等待终态并结算任务与派发记录。
    ledger: Arc<BackgroundLedger>,
    /// 元数据存储：子会话建好之后、提交运行之前把这次派发的元数据落盘（降级同步时交给临时
    /// 构造的同步执行）。
    metadata: Arc<dyn SubagentMetadataStore>,
}

impl BackgroundExecution {
    /// 用运行时、会话服务、任务运行时端口、结果层、后台监控台账与元数据存储构造后台执行。
    ///
    /// 装配方在 `apply` 时把上游服务包进 `Arc`、把任务运行时端口（注册表缺席时为不可用桩）、
    /// 结果层、**本代次唯一的**监控台账与**本代次唯一的**元数据存储一并交给这里；测试按同样的
    /// 形状包装替身。
    pub fn new(
        runtime: Arc<AgentRuntimeService>,
        session: Arc<SessionService>,
        task_runtime: Arc<dyn TaskRuntimePort>,
        results: Arc<dyn SubagentResults>,
        ledger: Arc<BackgroundLedger>,
        metadata: Arc<dyn SubagentMetadataStore>,
    ) -> Self {
        Self {
            runtime,
            session,
            task_runtime,
            results,
            ledger,
            metadata,
        }
    }

    /// 降级同步：用同一份上游服务临时构造 [`SyncExecution`] 并返回它的结果。
    ///
    /// 只在 [`TaskRuntimePort::is_available`] 说“不可用”时调用：构造只复制 `Arc`，没有额外
    /// 状态；走的是完整的同步路径（建会话 → 元数据 → 提交 → 等待终态），因此结果里的
    /// `actual_form` 天然是 `Sync`。
    async fn degrade_to_sync(
        &self,
        plan: DispatchPlan,
    ) -> Result<DispatchResult, AgentCoordinationError> {
        SyncExecution::new(
            Arc::clone(&self.runtime),
            Arc::clone(&self.session),
            Arc::clone(&self.results),
            Arc::clone(&self.metadata),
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

            // 2.1 子会话已经建好：把这次派发的台账第一次落盘。盘上的 id 是最终 id；写失败只记
            //     WARN，不影响后台执行。
            self.results.persist_dispatch(plan.clone()).await;

            // 2.2 子会话已经建好：把这次派发的元数据落盘，此后它与子代理一一对应。写失败只记
            //     WARN，元数据是旁路事实，不改写派发结果。
            record_metadata(self.metadata.as_ref(), &plan).await;

            // 3. 登记任务：一次派发登记一次；回执里的句柄用于结算（终止按任务编号）。
            let receipt = match self.task_runtime.register(registration(&plan)) {
                Ok(receipt) => receipt,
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

            // 4. 输出位置随回执给出：后台结果必须有它，缺了就按起步失败结算再报出。
            let handle = receipt.handle;
            let Some(output) = receipt.output else {
                tracing::warn!(
                    "the task runtime registered a background task without an output file"
                );
                settle(self.task_runtime.as_ref(), &handle);
                return Err(AgentCoordinationError::Task {
                    detail: NO_OUTPUT_DETAIL.to_owned(),
                });
            };

            // 5. 提交运行：非交互，后台没有实时应答的接收方。
            let submission = match run_background(
                &self.runtime,
                &plan,
                session_id.clone(),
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
            // 6. 交给后台监控台账：它等终态，并按运行报告结算任务与派发记录。台账已随代次退出
            //    关闭时只记 WARN——运行已经受理，写不进监控不改写派发结果。
            if let Err(error) = self.ledger.track(
                Arc::clone(&self.runtime),
                Arc::clone(&self.results),
                handle.clone(),
                submission,
                plan.agent_id.clone(),
                session_id,
                // 派发记录的落点由父会话决定：监控台账收场时按它定位盘上的那份记录。
                plan.parent_session_id.clone(),
            ) {
                tracing::warn!(
                    agent_id = %plan.agent_id,
                    code = error.code(),
                    "the accepted background run could not be tracked by the background ledger"
                );
            }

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

/// 后台与继承型共用的登记上下文：两者登记的是同一种任务，归属口径完全一致。
///
/// - `owner_session_id` 取**父会话**（调用方所在会话）：它是登记簿的 `owner`，`task.*` 事件的
///   `sessionID`、按会话清理与并发计数都记在它名下，父级界面因此能看到自己派生的任务；
/// - `parent_session_id` 取同一个父会话：主会话直接派发时它就是调用方会话，嵌套派发时仍是
///   直接父会话；
/// - `root_session_id` 取同一个父会话，**只作诊断**：当前派发链路拿不到真正的顶层会话；
/// - `tool_call` 取计划里的工具调用：`Agent` 工具发起的派发带着调用编号与轮次，内部派发为空；
/// - `attributes` 写 `agent_type = plan.definition_name` 与 `parent_agent_id = plan.parent_agent_id`：
///   事件属性是这两个事实唯一的对外通道，模型侧的任务通知文本与对外事件都靠它说明派生关系；
/// - `counts_as_subagent = true`：两条路径登记的都是子代理，计入会话并发子代理数。
///
/// 旧端口要求 `owner_session_id` 是**子会话**且必须真实存在；本轮刻意改成父会话（设计 §7.3），
/// 不要在调用点把子会话标识塞回来。
pub(crate) fn registration(plan: &DispatchPlan) -> TaskRegistration {
    TaskRegistration {
        kind: TaskKind::LocalAgent,
        description: plan.input.description.clone(),
        root_session_id: plan.parent_session_id.clone(),
        owner_session_id: plan.parent_session_id.clone(),
        parent_session_id: Some(plan.parent_session_id.clone()),
        // 工具发起的派发带着调用编号与轮次；内部派发（hook、恢复）的计划里没有，保持 `None`。
        tool_call: plan.input.tool_call.clone(),
        attributes: {
            let mut attributes = serde_json::Map::new();
            attributes.insert(
                AGENT_TYPE_ATTRIBUTE.to_owned(),
                serde_json::Value::String(plan.definition_name.clone()),
            );
            // 派发层固定写入调用方自己的代理标识；缺省时不写键，而不是写空值。
            if let Some(parent) = &plan.parent_agent_id {
                attributes.insert(
                    PARENT_AGENT_ID_ATTRIBUTE.to_owned(),
                    serde_json::Value::String(parent.as_str().to_owned()),
                );
            }
            attributes
        },
        counts_as_subagent: true,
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
        .run_agent(RunAgentRequest::new(
            session_id,
            Prompt::text(plan.input.task_prompt.clone()),
            agent_options,
        ))
        .await
        .map(|receipt| receipt.submission_id)
        .map_err(crate::error::agent_error)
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
