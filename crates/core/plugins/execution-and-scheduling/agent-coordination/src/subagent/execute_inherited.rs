//! 继承型 fork：从父会话分叉出子会话，登记任务后立即返回。
//!
//! 继承型是“后台 + 分叉”：子会话不是新建的，而是由 [`SessionForkService`] 从父会话复制消息链
//! 得到（新会话标识即子代理标识），随后与后台形态做同样的事——登记任务、提交运行、立即返回。
//! 差别只在子会话的来源、代理身份取新会话标识、登记归属取分叉会话，以及**拒绝发生在分叉之前**。
//!
//! # 步骤（顺序固定）
//!
//! 1. **先查能力，再做任何会话动作**：任务运行时不可用，或宿主没有注入分叉服务，直接返回
//!    [`AgentCoordinationError::BackgroundUnavailable`]。这一步必须先于分叉，否则一次注定被拒的
//!    请求会留下孤儿会话——会话分叉不可撤销，孤儿比失败更难收拾。
//! 2. `fork_session(父会话, None, None, None)`：在最新消息处分叉、不设自定义标题、只复制可达
//!    消息。返回的新会话标识就是子代理标识，本层不再另外铸造。
//! 3. 登记任务：与后台形态同一份 `TaskRegistration`，但 `owner_session_id` 取**分叉出来的子会话
//!    标识**（裁决 40）：登记表的拥有者绝不能指向一个不存在的会话，而计划里的 `agent_id` 在继承型
//!    里从不作为会话存在。`root_session_id` 与 `parent_session_id` 仍是父会话。
//!
//!    分叉成功说明分叉能力在场，此后端口再报 `Unavailable` **不再降级**（裁决 39）：这里记一条
//!    固定 WARN，并以 [`AgentCoordinationError::Task`] 报出，`detail` 固定为
//!    `"the task runtime refused a registration it had reported as available after the session was forked; the forked child session is left behind"`
//!    ——它明确写着分叉出来的子会话仍然存在。
//! 4. [`TaskRuntimePort::mark_running`]：快照只用于诊断；推进失败不阻断执行，理由与后台相同
//!    （见 `mark_running_or_warn`）。
//! 5. [`TaskRuntimePort::output_ref`]：运行时在登记后创建输出文件，这里取一次引用。继承型结果的
//!    载荷没有输出位置字段（位置随任务台账查询），因此这次调用只做可用性/存在性校验；取不到就
//!    按起步失败结算已登记的任务再返回错误。
//! 6. 提交运行：`interactive = Some(false)`，代理身份取分叉出来的会话标识，`parent_agent_id`
//!    取调用方代理标识。受理之后立刻把回执里的 `submission_id` 写回台账（与后台形态同一口径），
//!    写台账失败只记 WARN，不改写派发结果。
//! 7. 立即返回 [`DispatchResult::Inherited`]，**不等待** `wait_submission`。
//!
//! # 分叉之后失败会留下孤儿会话
//!
//! 第 2 步成功之后，分叉出来的子会话已经真实存在。之后**任何**失败——登记被拒、输出引用拿
//! 不到、运行提交失败——都不会删除它：分叉不可撤销，回滚属于会话生命周期（后续任务）的职责，
//! 本层只能把真实错误报出去。因此继承型的失败路径上，除错误之外还会留下一个孤儿会话；`register`
//! 被拒时 WARN 与 `detail` 都明说这一点，其余路径按同一口径理解。
//!
//! # 为什么分叉失败不是 `BackgroundUnavailable`
//!
//! [`AgentCoordinationError::BackgroundUnavailable`] 的语义是“本宿主没有这项能力”，调用方据此
//! 知道换宿主或换形态才有意义。分叉服务在场却返回 `ForkError::Persistence` 是**真实失败**：
//! 能力在，这次操作没成功。把它说成能力缺失会让调用方误以为降级就能绕过，也让运维看不到故障。
//! 因此持久化失败映射成 [`AgentCoordinationError::Internal`]，`detail` 保留上游原因——桩实现与
//! 真实的持久化故障因此可以区分。其余分叉错误走 `crate::error::fork_error` 的统一映射
//! （源会话不存在、锚点不存在、入参非法）。
//!
//! # 本层没有落点的能力
//!
//! - **隔离工作区**：设计里 fork 只有显式请求隔离时才建临时工作区。本任务不做工作区步骤，
//!   因此结果里的 `workspace_path` 与 `workspace_branch` 恒为 `None`，不得据此认为隔离已经生效；
//! - **轮次上限**：与后台形态一样，[`DispatchPlan::max_turns`] 没有可施加的位置；
//! - **普通会话创建**：本形态不调 `create_session`，子会话完全由分叉产生。结构里持有会话服务
//!   只是为了与另两种形态共用同一份装配，供后续隔离工作区与转录读取复用。
//!
//! # 失败约定
//!
//! 分叉、登记与运行提交各自经 `crate::error` 的唯一翻译点映射；`detail` 是上游原文，按
//! `crate::error` 的模块规则只留在进程内错误对象里（“端口反悔”那一处固定文案是本层对故障的
//! 定性，不是上游原因）。

use std::sync::Arc;

use agent_coordination_contracts::AgentCoordinationError;
use agent_coordination_contracts::ports::{TaskError, TaskRuntimePort};
use agent_coordination_contracts::subagent::{BoxFuture, DispatchResult, InheritedResult};
use agent_runtime_contracts::execution_and_scheduling::AgentId as RuntimeAgentId;
use agent_runtime_contracts::services::execution_and_scheduling::AgentRuntimeService;
use context_management_contracts::session::service::{SessionForkService, SessionService};
use core_contracts::AgentId;

use crate::subagent::execute_background::{
    mark_running_or_warn, output_ref_or_settle, registration, run_background, settle,
};
use crate::subagent::execute_sync::{SubagentExecution, agent_options, record_submission};
use crate::subagent::result::SubagentResults;
use crate::subagent::types::DispatchPlan;

/// 分叉之后登记被拒时的固定 `detail`，与同一条 WARN 正文一致：它必须说明分叉仍然在场。
const REFUSED_REGISTRATION_AFTER_FORK_DETAIL: &str = "the task runtime refused a registration it had reported as available after the session was forked; the forked child session is left behind";

/// 继承型 fork：分叉父会话 → 登记任务 → 提交运行 → 立即返回。
///
/// 四个上游依赖以 `Arc` 共享（服务槽不是 `Clone`）。分叉服务是 `Option`：宿主没有会话分叉能力
/// 时不注入，本形态据此在分叉之前拒绝。构造一次即可复用任意多次派发，本结构内部无可变状态。
pub struct InheritedExecution {
    /// 代理运行时服务：受理分叉会话上的后台输入。
    runtime: Arc<AgentRuntimeService>,
    /// 会话服务：本形态不建普通会话（子会话由分叉产生）。
    ///
    /// 保留它是为了让三种形态持有同一份装配，后续的隔离工作区与转录读取还需要它；本任务不读，
    /// 因此标注为暂时未使用，避免把“还没用到”误读成“已经用了”。
    #[allow(
        dead_code,
        reason = "the inherited form creates no regular session; the handle is kept for the follow-up workspace and transcript steps"
    )]
    session: Arc<SessionService>,
    /// 会话分叉服务；`None` 表示宿主没有这项能力。
    fork: Option<Arc<SessionForkService>>,
    /// 任务运行时端口：登记、推进、取输出与结算后台任务。
    task_runtime: Arc<dyn TaskRuntimePort>,
    /// 结果层：把这次运行的 submission 标识写回台账。
    results: Arc<dyn SubagentResults>,
}

impl InheritedExecution {
    /// 用运行时、会话服务、可选的分叉服务、任务运行时端口与结果层构造继承型执行。
    ///
    /// `fork` 为 `None` 时表示宿主没有注入 [`SessionForkService`]，本形态的一切派发都会被拒绝。
    pub fn new(
        runtime: Arc<AgentRuntimeService>,
        session: Arc<SessionService>,
        fork: Option<Arc<SessionForkService>>,
        task_runtime: Arc<dyn TaskRuntimePort>,
        results: Arc<dyn SubagentResults>,
    ) -> Self {
        Self {
            runtime,
            session,
            fork,
            task_runtime,
            results,
        }
    }
}

impl SubagentExecution for InheritedExecution {
    /// 见 [`SubagentExecution::execute`] 与模块文档的步骤说明。
    fn execute<'a>(
        &'a self,
        plan: DispatchPlan,
    ) -> BoxFuture<'a, Result<DispatchResult, AgentCoordinationError>> {
        Box::pin(async move {
            // 1. 能力检查先于一切会话动作：被拒绝的请求不留孤儿分叉。
            let Some(fork) = self.fork.as_ref() else {
                return Err(AgentCoordinationError::BackgroundUnavailable);
            };
            if !self.task_runtime.is_available() {
                return Err(AgentCoordinationError::BackgroundUnavailable);
            }

            // 2. 分叉父会话：新会话标识就是子代理标识，本层不再另铸。
            //
            // 分叉的源是调用方所在的会话（计划里的父会话，与 `plan.caller.session_id` 同值）；
            // 分叉契约要的是 `SessionId`，不是调用方的 `AgentId`。
            let child_session_id = fork
                .api
                .fork_session(&plan.parent_session_id, None, None, None)
                .await
                .map_err(|error| crate::error::fork_error(&plan.parent_session_id, error))?;

            // 3. 登记任务：与后台同形，但拥有者是分叉出来的子会话（裁决 40）。
            let handle = match self
                .task_runtime
                .register(registration(&plan, child_session_id.clone()))
            {
                Ok(handle) => handle,
                // 分叉能力在场、登记却反悔：不回退同步（分叉已经发生），按真实失败报出（裁决 39）。
                Err(TaskError::Unavailable) => {
                    tracing::warn!(
                        "the task runtime refused a registration it had reported as available after the session was forked; the forked child session is left behind"
                    );
                    return Err(AgentCoordinationError::Task {
                        detail: REFUSED_REGISTRATION_AFTER_FORK_DETAIL.to_owned(),
                    });
                }
                Err(error) => return Err(crate::error::task_error(error)),
            };

            // 4. 推进到运行中：快照只用于诊断，推进失败不阻断执行。
            mark_running_or_warn(self.task_runtime.as_ref(), &handle);

            // 5. 输出引用：只做校验，位置随任务台账查询（继承型结果没有这个字段）。
            output_ref_or_settle(self.task_runtime.as_ref(), &handle)?;

            // 6. 提交运行：身份取分叉出来的会话，父代理仍是调用方。
            let mut options = agent_options(&plan);
            options.agent_id = RuntimeAgentId::from(child_session_id.as_str());
            options.parent_agent_id = Some(RuntimeAgentId::from(plan.caller.agent_id.as_str()));
            let submission =
                match run_background(&self.runtime, &plan, child_session_id.clone(), options).await
                {
                    Ok(submission) => submission,
                    Err(error) => {
                        settle(self.task_runtime.as_ref(), &handle);
                        return Err(error);
                    }
                };
            // 受理之后立刻把提交标识写回台账（与后台形态同一口径）。
            record_submission(self.results.as_ref(), &plan, &submission).await;

            // 7. 受理即返回：子会在后台推进，父级继续工作。
            Ok(DispatchResult::Inherited(InheritedResult {
                agent_id: AgentId::from(child_session_id.as_str()),
                task_id: handle.task_id,
                // 工作区隔离不在本任务范围内：不建临时 worktree，也不假装建过。
                workspace_path: None,
                workspace_branch: None,
            }))
        })
    }
}
