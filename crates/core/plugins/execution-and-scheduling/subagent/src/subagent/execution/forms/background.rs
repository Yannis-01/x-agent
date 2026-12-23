//! 后台执行：建子会话 →（可选）登记任务 → 提交运行后立即返回，由任务运行时或内存记录跟踪结果。
//!
//! 后台形态与同步形态的差别只有两处：**等不等**与**记不记账**。子会话参数、运行选项与提示词
//! 完全一致（建会话也直接复用 `session::create_child_session`），后台在
//! `run_agent` 受理后立刻返回 [`BackgroundResult`]，父级不必等子代理终态。
//!
//! # 静默后台
//!
//! [`DispatchInput::silent`](subagent_contracts::subagent::DispatchInput::silent) 与运行方式正交，
//! 后台也接受静默请求：子会话照建、运行照提交，但**不**写派发台账文件、**不**写元数据、**不**
//! 登记任务、**不**发结果通知，收场只写内存派发记录。静默口径因此不依赖任务运行时（可用性检查与
//! 降级都不适用），结果里的 `task_id` 与 `output_path` 都是 `None`。
//!
//! # 步骤（顺序固定）
//!
//! 1. **任务运行时不可用 → 降级同步**（仅非静默）：用同一份运行时/会话服务临时构造
//!    [`SyncExecution`] 并原样返回它的结果。这是本层**唯一**的降级点，依据是
//!    [`TaskRuntimePort::is_available`]；降级结果里的 `actual_form` 仍是 `Sync`，调用方据此
//!    区分形态。
//! 2. 建子会话：与同步形态同一个函数、同一组参数、同一套错误映射；返回的子会话标识被绑定下来，
//!    后续 `run_agent` 直接用这个值，不再从计划重新推导。
//!
//! **2.1 元数据落盘**（仅非静默）：把这次派发的元数据落到父会话的 `subagents/agent-<id>.meta.json`
//! （与同步形态同一个
//! [`record_metadata`](crate::subagent::result::metadata::record_metadata)）——子会话已经存在，
//! 元数据与它一一对应；写失败只记 WARN，不改写派发结果。静默派发直接在 2.0 之后转入静默收场
//! （见 [`BackgroundExecution::finish_silent`]）。
//!
//! 3. 登记任务：`kind = LocalAgent`、`description = 任务描述`、
//!    `owner_session_id = 父会话`（登记簿的 `owner`，按设计 §7.3 的口径是父/leader 会话）、
//!    `parent_session_id = Some(父会话)`、`root_session_id = 父会话`（只作诊断）、
//!    `tool_call` 取计划里的工具调用（工具入口带调用编号与轮次）、`attributes` 带子代理类型与
//!    父代理标识。
//!
//!    可用性检查已经放行，此后端口再报 [`TaskError::Unavailable`] **不再降级**（裁决 37）：
//!    降级会重走一遍建会话，与已经建好的同标识会话撞成 `AlreadyExists`，把“端口反悔”这个真实
//!    故障伪装成调用方 bug。这里记一条固定 WARN，并以 [`SubagentError::Task`] 报出，
//!    `detail` 固定为 `"the task runtime refused a registration it had reported as available"`。
//!    其余任务错误按 `crate::error::task_error` 映射——配额、入参与并发冲突都是真实失败。
//! 4. **取登记回执里的输出位置**：登记簿在启动闭包里创建输出文件，位置随回执一并给出，因此这里
//!    不再单独调用取输出的方法。后台结果的输出字段是必填的（[`BackgroundResult::output_path`]），
//!    回执没有输出即这次尝试没法交付结果：先按第 6 步的“起步失败”结算已登记的任务，再报出
//!    `detail` 固定为 `"the task runtime registered a background task without an output file"` 的
//!    任务错误，不降级（裁决 39）——任务不能悬着，也不能借降级重来。
//!
//!    句柄一给出就把这次运行登记进进度上报表（[`SubagentProgress`]）：此后子会话的每一轮由
//!    agent-runtime 的轮次与工具调用事件驱动，按轮写进任务登记簿。登记必须在 `run_agent`
//!    **之前**，否则运行一开始的工具调用会漏报；起步失败的各分支在返回之前删除表项。
//! 5. 提交运行：交互式语义取自进程的启动上下文，运行请求不携带它。受理之后立刻把回执里的
//!    `submission_id` 写回台账（[`crate::subagent::SubagentResults::attach_submission`]）：此后列表
//!    与查询看到的是"这次尝试提交成了哪一条"，续命也按同一标识对齐运行时。写台账失败只记 WARN，
//!    不改写派发结果。
//! 6. **交给在途 activation 表**：受理成功后调
//!    [`Activations::track`](crate::subagent::execution::Activations::track)，由监控任务等待终态、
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
//! [`TaskTerminalStatus::Failed`]、摘要是失败分类加可外传的原因码（`start_failed`，有原因时
//! 写成 `start_failed: <原因码>`）：父级能从任务台账看到这次尝试失败、卡在哪一步，而不是永远
//! 停在 `Running`、或者只看到一句没有下文的“失败”。结算本身失败只记日志——运行时不接受结算
//! 时，任务已经不在本层能控制的范围里。
//!
//! # 受理之后的结算归在途 activation 表
//!
//! 受理成功之后本层就返回了：等待终态、按报告结算任务与派发记录是
//! [`Activations`] 的职责。本层只把这次运行的凭据（任务句柄、提交标识、代理与会话标识）
//! 交给它，不保留任何等待状态。
//!
//! # 失败约定
//!
//! 上游错误仍走 `crate::error` 的唯一翻译点：会话创建、任务登记与运行提交各自映射，`detail`
//! 是上游原文，按 `crate::error` 的模块规则只留在进程内错误对象里。唯一不从上游原样取的
//! `detail` 是“端口反悔”与“回执没有输出”那两处固定文案：它们是本层对故障的定性，不是上游
//! 给出的原因。
//!
//! # 计划字段的落点
//!
//! [`DispatchPlan::max_turns`] 由 [`run_background`] 写进 `RunAgentRequest.limits`；后台与
//! 继承型共用这一条提交路径，Runtime 的 Loop 因此按同一上限限制轮数。
//!
//! # 隔离工作副本
//!
//! 请求隔离（[`DispatchPlan::isolation`]）时，本层在子会话建好之后为它建立工作副本，并把凭据
//! 交给在途 activation 表：运行收场（完成、失败或被终止）后由台账收尾——没有未提交变更就删除，有
//! 变更就保留。运行**没有开始**的失败路径（登记被拒、回执没有输出、提交失败）由本层自己收尾，
//! 否则副本无人认领。后台结果没有工作区字段，路径按子会话元数据与子会话查询。

use std::sync::Arc;

use agent_runtime_contracts::execution_and_scheduling::{
    AgentOptions, Prompt, RunAgentRequest, SubmissionId,
};
use agent_runtime_contracts::services::execution_and_scheduling::AgentRuntimeService;
use context_management_contracts::session::service::SessionService;
use core_contracts::SessionId;
use subagent_contracts::SubagentError;
use subagent_contracts::SubagentWorkspacePort;
use subagent_contracts::WorkspaceLease;
use subagent_contracts::ports::{TaskError, TaskRuntimePort};
use subagent_contracts::subagent::{
    BackgroundResult, BoxFuture, DispatchResult, ResultOwner, SubagentForm, SubagentMetadataStore,
};

use crate::subagent::execution::activation::{Activations, SilentRun, TrackedRun};
use crate::subagent::execution::isolation;
use crate::subagent::execution::options::agent_options;
use crate::subagent::execution::session::create_child_session;
use crate::subagent::execution::submission::record_submission;
use crate::subagent::execution::task::cancel::cancel_hook;
use crate::subagent::execution::task::progress::SubagentProgress;
use crate::subagent::execution::task::round;
use crate::subagent::execution::{SubagentExecution, SyncExecution};
use crate::subagent::result::SubagentResults;
use crate::subagent::result::metadata::record_metadata;
use crate::subagent::types::DispatchPlan;

/// 登记被其声称可用的端口拒绝时的固定 `detail`，与同一条 WARN 正文一致。
const REFUSED_REGISTRATION_DETAIL: &str =
    "the task runtime refused a registration it had reported as available";

/// 登记回执没有输出位置时的固定 `detail`，与同一条 WARN 正文一致。
const NO_OUTPUT_DETAIL: &str =
    "the task runtime registered a background task without an output file";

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
    /// 在途 activation 表：受理成功后由它等待终态并结算任务与派发记录。
    ledger: Arc<Activations>,
    /// 进度上报表：任务登记之后、提交运行之前登记这次运行，让轮次事件能写进任务登记簿。
    progress: Arc<SubagentProgress>,
    /// 元数据存储：子会话建好之后、提交运行之前把这次派发的元数据落盘（降级同步时交给临时
    /// 构造的同步执行）。
    metadata: Arc<dyn SubagentMetadataStore>,
    /// 隔离工作副本端口：请求隔离时为子会话建副本，收场后由在途 activation 表收尾。
    workspace: Arc<dyn SubagentWorkspacePort>,
}

impl BackgroundExecution {
    /// 用运行时、会话服务、任务运行时端口、结果层、在途 activation 表、进度上报表与元数据存储构造
    /// 后台执行。
    ///
    /// 装配方在 `apply` 时把上游服务包进 `Arc`、把任务运行时端口（注册表缺席时为不可用桩）、
    /// 结果层、**本代次唯一的**监控台账、**本代次唯一的**进度上报表与**本代次唯一的**元数据存储
    /// 一并交给这里；测试按同样的形状包装替身。`workspace` 是隔离工作副本端口，宿主没有这项能力
    /// 时注入 [`DisabledWorkspace`](subagent_contracts::DisabledWorkspace)。
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        runtime: Arc<AgentRuntimeService>,
        session: Arc<SessionService>,
        task_runtime: Arc<dyn TaskRuntimePort>,
        results: Arc<dyn SubagentResults>,
        ledger: Arc<Activations>,
        progress: Arc<SubagentProgress>,
        metadata: Arc<dyn SubagentMetadataStore>,
        workspace: Arc<dyn SubagentWorkspacePort>,
    ) -> Self {
        Self {
            runtime,
            session,
            task_runtime,
            results,
            ledger,
            progress,
            metadata,
            workspace,
        }
    }

    /// 静默后台的收场：不写盘、不登记任务，只提交运行并交给无任务监视。
    ///
    /// 子会话与工作副本已经在调用前建好；运行没有开始就由本层收尾工作副本，开始之后交给无任务
    /// 监视。子会话已经存在，因此提交之前先登记在途运行（权限改写据此把它的 `Ask` 改成拒绝）；
    /// 静默派发没有任务句柄，轮次只推进不上报。结果仍是 [`DispatchResult::Background`]，只是
    /// `task_id` 与 `output_path` 为 `None`——静默没有任务登记，也没有输出文件。
    async fn finish_silent(
        &self,
        plan: DispatchPlan,
        session_id: SessionId,
        lease: Option<WorkspaceLease>,
    ) -> Result<DispatchResult, SubagentError> {
        round::track(
            &self.progress,
            &plan,
            &session_id,
            None,
            SubagentForm::Background,
        );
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
                self.progress.forget(&session_id);
                // 运行没有开始：工作副本由本层收尾，不留无人认领的目录。
                isolation::release(&self.workspace, lease).await;
                return Err(error);
            }
        };
        // 受理之后把提交标识写回内存记录：wait/terminate 都按它工作。
        record_submission(self.results.as_ref(), &plan, &submission).await;
        // 交给无任务监视：等终态、写回内存记录，不发通知；工作副本的收尾与表项的删除都在收场时做。
        if let Err(error) = self.ledger.track_silent(SilentRun {
            runtime: Arc::clone(&self.runtime),
            results: Arc::clone(&self.results),
            workspace: Arc::clone(&self.workspace),
            progress: Arc::clone(&self.progress),
            submission,
            agent_id: plan.agent_id.clone(),
            session_id: session_id.clone(),
            parent_session: plan.parent_session_id.clone(),
            lease,
        }) {
            self.progress.forget(&session_id);
            agent_telemetry::event!(
                Warn,
                "the accepted silent background run could not be tracked by the activations table",
            );
            tracing::warn!(
                target: crate::LOG_TARGET,
                agent_id = %plan.agent_id,
                code = error.code(),
                "the accepted silent background run could not be tracked by the activations table"
            );
        }

        Ok(DispatchResult::Background(BackgroundResult {
            agent_id: plan.agent_id.clone(),
            description: plan.input.description.clone(),
            task_prompt: plan.input.task_prompt.clone(),
            // 静默不登记任务：没有输出文件，也没有任务编号。
            output_path: None,
            result_owner: ResultOwner::Parent,
            task_id: None,
        }))
    }

    /// 降级同步：用同一份上游服务临时构造 [`SyncExecution`] 并返回它的结果。
    ///
    /// 只在 [`TaskRuntimePort::is_available`] 说“不可用”时调用（静默后台不走这里：它不登记
    /// 任务，不需要降级）：构造只复制 `Arc`，没有额外
    /// 状态；走的是完整的同步路径（建会话 → 元数据 → 提交 → 等待终态），因此结果里的
    /// `actual_form` 天然是 `Sync`，隔离工作副本也由同步路径自己建立与收尾。
    async fn degrade_to_sync(&self, plan: DispatchPlan) -> Result<DispatchResult, SubagentError> {
        SyncExecution::new(
            Arc::clone(&self.runtime),
            Arc::clone(&self.session),
            Arc::clone(&self.task_runtime),
            Arc::clone(&self.results),
            Arc::clone(&self.progress),
            Arc::clone(&self.metadata),
            Arc::clone(&self.workspace),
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
    ) -> BoxFuture<'a, Result<DispatchResult, SubagentError>> {
        Box::pin(async move {
            // 1. 没有任务运行时就没有可跟踪的后台：直接按同步执行，不登记任何任务。静默后台不
            //    登记任务，因此不受这项能力限制，也不降级。
            if !plan.is_silent() && !self.task_runtime.is_available() {
                return self.degrade_to_sync(plan).await;
            }

            // 1.1 隔离能力检查先于建会话：请求了隔离而宿主没有这项能力时，不能在共享工作目录里
            //     建出子会话再拒绝。
            isolation::ensure_available(&plan, &self.workspace)?;

            // 2. 子会话与同步形态同参数；标识绑定下来，后文不再从计划重新推导。
            let session_id = create_child_session(&self.session, &plan).await?;

            // 2.0 子会话已经建好：请求隔离时为它建立工作副本，子会话的工作目录随之切进副本。
            let lease = isolation::provision(&plan, &self.workspace, &session_id).await?;

            // 2.1 静默请求在这里转入静默收场：不写台账与元数据、不登记任务。
            if plan.is_silent() {
                return self.finish_silent(plan, session_id, lease).await;
            }

            // 2.1 子会话已经建好：把这次派发的台账第一次落盘。盘上的 id 是最终 id；写失败只记
            //     WARN，不影响后台执行。
            self.results.persist_dispatch(plan.clone()).await;

            // 2.2 子会话已经建好：把这次派发的元数据落盘，此后它与子代理一一对应。写失败只记
            //     WARN，元数据是旁路事实，不改写派发结果；隔离路径随之写进 `worktreePath`。
            record_metadata(
                self.metadata.as_ref(),
                &plan,
                lease.as_ref().map(|lease| lease.path.as_path()),
            )
            .await;

            // 3. 登记任务：一次派发登记一次；回执里的句柄用于结算（终止按任务编号）。
            //    与唤醒轮次共用同一份登记实现（[`round::register`]）——归属口径、同 id 重开与
            //    重试窗口只能有一处定义。取消钩子让通用任务取消接口可用：停止时先中断 Run 并
            //    结算派发台账，任务终态由登记簿在调用钩子之后自己写。
            let cancel = cancel_hook(Arc::clone(&self.runtime), Arc::clone(&self.results), &plan);
            let receipt =
                match round::register(self.task_runtime.as_ref(), &plan, false, cancel).await {
                    Ok(receipt) => receipt,
                    // 可用性检查已经放行，登记才反悔：按真实失败报出，不回退同步（裁决 37）。
                    Err(TaskError::Unavailable) => {
                        agent_telemetry::event!(
                            Warn,
                            "the task runtime refused a registration it had reported as available",
                        );
                        tracing::warn!(
                            target: crate::LOG_TARGET,
                            "the task runtime refused a registration it had reported as available"
                        );
                        // 运行不会开始：工作副本由本层收尾，不留无人认领的目录。
                        isolation::release(&self.workspace, lease).await;
                        return Err(SubagentError::Task {
                            detail: REFUSED_REGISTRATION_DETAIL.to_owned(),
                            cause: Some("task.registration_refused".into()),
                        });
                    }
                    Err(error) => {
                        isolation::release(&self.workspace, lease).await;
                        return Err(crate::error::task_error(error));
                    }
                };

            // 4. 输出位置随回执给出：后台结果必须有它，缺了就按起步失败结算再报出。
            let handle = receipt.handle;
            // 4.1 登记在途运行：任务回执已经给出句柄，此后这个子会话每一轮都会写进登记簿。放在
            //     `run_agent` **之前**：运行时可能在另一个任务里立刻开始跑，晚一步就会漏掉运行
            //     一开始的工具调用；权限改写也按这次登记判断运行能不能等到审批答复。起步失败的
            //     各分支在返回之前自己删表项（见本步骤之后的分支）。
            round::track(
                &self.progress,
                &plan,
                &session_id,
                Some(handle.clone()),
                SubagentForm::Background,
            );
            let Some(output) = receipt.output else {
                agent_telemetry::event!(
                    Warn,
                    "the task runtime registered a background task without an output file",
                );
                tracing::warn!(
                    target: crate::LOG_TARGET,
                    "the task runtime registered a background task without an output file"
                );
                round::abandon(
                    self.task_runtime.as_ref(),
                    &self.progress,
                    &session_id,
                    Some(&handle),
                    Some("task.output_unavailable"),
                );
                isolation::release(&self.workspace, lease).await;
                return Err(SubagentError::Task {
                    detail: NO_OUTPUT_DETAIL.to_owned(),
                    cause: Some("task.output_unavailable".into()),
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
                    round::abandon(
                        self.task_runtime.as_ref(),
                        &self.progress,
                        &session_id,
                        Some(&handle),
                        error.cause(),
                    );
                    // 运行没有开始：工作副本由本层收尾。
                    isolation::release(&self.workspace, lease).await;
                    return Err(error);
                }
            };
            // 受理之后立刻把提交标识写回台账：后台记录此后既能按标识对齐运行时，也能被查询看到。
            record_submission(self.results.as_ref(), &plan, &submission).await;
            // 6. 交给在途 activation 表：它等终态，并按运行报告结算任务与派发记录；进度表项的删除与工作
            //    副本的收尾也都交给它——前者要在运行不再产生轮次时删，后者要在收场时才知道有没有
            //    未提交变更。台账已随代次退出关闭时只记 WARN：运行已经受理，写不进监控不改写派发
            //    结果；此时进度表项在这里删除（否则长驻进程会一直留着这条没人清理的记录），副本
            //    留给陈旧清理。
            if let Err(error) = self.ledger.track(TrackedRun {
                runtime: Arc::clone(&self.runtime),
                results: Arc::clone(&self.results),
                task_runtime: Arc::clone(&self.task_runtime),
                progress: Arc::clone(&self.progress),
                workspace: Arc::clone(&self.workspace),
                handle: handle.clone(),
                submission,
                agent_id: plan.agent_id.clone(),
                session_id: session_id.clone(),
                // 派发记录的落点由父会话决定：收场时按它定位盘上的那份记录。
                parent_session: plan.parent_session_id.clone(),
                lease,
            }) {
                self.progress.forget(&session_id);
                agent_telemetry::event!(
                    Warn,
                    "the accepted background run could not be tracked by the activations table",
                );
                tracing::warn!(
                    target: crate::LOG_TARGET,
                    agent_id = %plan.agent_id,
                    code = error.code(),
                    "the accepted background run could not be tracked by the activations table"
                );
            }

            // 7. 受理即返回：父级继续工作，结果由任务运行时落盘。
            Ok(DispatchResult::Background(BackgroundResult {
                agent_id: plan.agent_id.clone(),
                description: plan.input.description.clone(),
                task_prompt: plan.input.task_prompt.clone(),
                output_path: Some(output.path),
                result_owner: ResultOwner::Parent,
                task_id: Some(handle.task_id),
            }))
        })
    }
}

/// 提交一次后台运行：不等待终态，返回这次受理的 submission 标识。
///
/// 后台与继承型共用：两者只差子会话标识与代理身份（继承型的身份来自分叉出来的会话），提示词、
/// 插队语义与交互式语义完全一致。`steer = None` 让运行时按缺省排队规则处理。轮次上限从计划
/// 写进 `RunAgentRequest.limits`，由 Runtime 的 Loop 执行。提交标识由调用方写回台账
/// （`record_submission`），本函数只把它交出去。
pub(crate) async fn run_background(
    runtime: &AgentRuntimeService,
    plan: &DispatchPlan,
    session_id: SessionId,
    agent_options: AgentOptions,
) -> Result<SubmissionId, SubagentError> {
    let mut request = RunAgentRequest::new(
        session_id,
        Prompt::text(plan.input.task_prompt.clone()),
        agent_options,
    );
    // 轮次预算属于单次 Run：`None` 保持不额外限制。
    request.limits.max_turns = plan.presenter.max_turns;
    runtime
        .api
        .run_agent(request)
        .await
        .map(|receipt| receipt.submission_id)
        .map_err(crate::error::agent_error)
}
