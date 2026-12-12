//! 继承型 fork：从父会话分叉出子会话，登记任务后立即返回。
//!
//! 继承型是“后台 + 分叉”：子会话不是新建的，而是由会话服务的
//! `SessionApi::fork_session`（[`SessionService`]）从父会话复制消息链得到（新会话标识即子代理
//! 标识），随后与后台形态做同样的事——登记任务、提交运行、立即返回。差别只在子会话的来源与
//! 代理身份（取新会话标识），以及**拒绝发生在分叉之前**。
//!
//! # 步骤（顺序固定）
//!
//! 1. **先查能力，再做任何会话动作**：任务运行时不可用就直接返回
//!    [`AgentCoordinationError::BackgroundUnavailable`]。这一步必须先于分叉，否则一次注定被拒的
//!    请求会留下孤儿会话——会话分叉不可撤销，孤儿比失败更难收拾。
//!    [`SessionService`] 是必需依赖，因此没有“宿主没有分叉服务”的拒绝分支；宿主实现的
//!    `SessionApi` 仍可能返回 `ForkError::Unsupported`（trait 缺省实现），那属于能力缺口，
//!    由 `crate::error::fork_error` 映射成 `BackgroundUnavailable`。
//! 2. **父会话必须是交互式的**：`AgentRuntimeService::status(父会话)` 的快照带受理时解析出的
//!    交互语义。`false`（headless/SDK/cron 父级）返回
//!    [`AgentCoordinationError::InheritForkNotInteractive`]；会话不存在返回 `SessionNotFound`；
//!    其余读失败返回 `Internal`（失败关闭，不猜“大概可以继承”）。这一步同样先于分叉：非交互
//!    父级派生出的继承型子代理没有审批应答方，先分叉只会留下孤儿会话。
//! 3. `fork_session(父会话, ForkOptions { mode: Clone, agent_id: Some(计划标识), at_anchor: None,
//!    custom_title: None, full: None })`：在最新消息处分叉、不设自定义标题、只复制可达消息。
//!    返回的新会话标识就是子代理标识，本层不再另外铸造。
//!
//!    `agent_id` **给出即表示子代理形态**：转录落在父会话目录的
//!    `subagents/agent-{子会话标识}.jsonl` 下（文件名用子会话标识，保证按会话 ID 两级反查），
//!    值本身随 `session/created` 的 `agentId` 参数透传。新会话标识由会话服务铸造并登记，因此它
//!    仍然可被会话服务直接驱动——形态只决定落盘位置。
//! 4. **校验父链接**：`ForkOutcome.parent_session_id` 必须等于计划里的父会话；不一致是实现方
//!    违约，返回 [`AgentCoordinationError::Internal`] 并且**不登记任务、不提交运行**。此时分叉
//!    出来的会话已经存在（不可回滚），但它不被本层采信。
//!
//! **4.2 元数据落盘**：记录键换成子会话标识之后、登记任务之前，把这次派发的元数据写到父会话
//! 的 `subagents/agent-<id>.meta.json`（[`crate::subagent::metadata_store`]）。写失败只记 WARN：
//! 分叉已经发生，元数据是旁路事实，不改写派发结果。
//!
//! 5. 登记任务：与后台形态同一份 `TaskRegistration`——`owner_session_id` 是**父会话**（登记簿的
//!    `owner`），`parent_session_id` 与 `root_session_id` 同样是父会话。**不**把分叉出来的子会话
//!    塞进归属字段：那会把 `task.*` 事件发到子会话上、让关闭父会话清不掉它（设计 §7.3 的口径纠正）。
//!
//!    分叉成功说明分叉能力在场，此后端口再报 `Unavailable` **不再降级**（裁决 39）：这里记一条
//!    固定 WARN，并以 [`AgentCoordinationError::Task`] 报出，`detail` 固定为
//!    `"the task runtime refused a registration it had reported as available after the session was forked; the forked child session is left behind"`
//!    ——它明确写着分叉出来的子会话仍然存在。
//! 6. 登记回执：继承型结果的载荷没有输出位置字段（位置随任务台账查询），因此回执里的输出只被
//!    丢弃，不做存在性校验——登记簿可能本来就不建输出文件，那不是失败。
//! 7. 提交运行：交互式语义取自进程的启动上下文，代理身份取分叉出来的会话标识，`parent_agent_id`
//!    取调用方代理标识。受理之后立刻把回执里的 `submission_id` 写回台账（与后台形态同一口径），
//!    写台账失败只记 WARN，不改写派发结果。
//! 8. **交给后台监控台账**：受理成功后调
//!    [`BackgroundLedger::track`](crate::subagent::BackgroundLedger::track)，由监控任务等待终态、
//!    按运行报告结算任务与派发记录。等待用的会话与派发记录的键**都是分叉出来的子会话**——见
//!    下文“记录键就是子会话标识”。台账已关闭时只记 WARN。
//! 9. 立即返回 [`DispatchResult::Inherited`]，**不等待** `wait_submission`。
//!
//! # 记录键就是子会话标识
//!
//! 派发层在分叉之前铸造计划标识，而契约要求 [`InheritedResult::agent_id`] 与
//! [`SubagentTask::agent_id`](crate::subagent::SubagentTask) 都等于子会话标识：终止、结果查询、
//! 批量等待与恢复都按这个标识定位记录，键不是它就会指向一个不存在的会话。因此第 4 步拿到子会话
//! 标识之后，本层**先**把派发记录与深度登记迁过去（[`SubagentResults::rekey`]），再走任务登记
//! 与运行提交；此后计划里的 `agent_id` 已是子会话标识，所有下游（提交编号、监控台账、结果
//! 载荷）因此用同一个键。
//!
//! 迁移只发生在协调器已经登记过记录的生产路径上；直接的执行层调用没有记录，迁移是 no-op。
//! 分叉之后、迁移之后的失败（登记被拒、运行提交失败）会把记录迁回计划标识再返回：失败结算由
//! 协调器按它手里的计划标识完成，台账里因此不会留下一条没人认领的记录。
//!
//! # 分叉之后失败会留下孤儿会话
//!
//! 第 2 步成功之后，分叉出来的子会话已经真实存在。之后**任何**失败——父链接不一致、登记被拒、
//! 运行提交失败——都不会删除它：分叉不可撤销，回滚属于会话生命周期（后续任务）的职责，本层
//! 只能把真实错误报出去。因此继承型的失败路径上，除错误之外还会留下一个孤儿会话；`register`
//! 被拒时 WARN 与 `detail` 都明说这一点，其余路径按同一口径理解。
//!
//! # 为什么分叉失败的类型决定调用方该做什么
//!
//! [`AgentCoordinationError::BackgroundUnavailable`] 的语义是“本宿主没有这项能力”，调用方据此
//! 知道换宿主或换形态才有意义。`ForkError::Unsupported` 正是这种情况（宿主实现的
//! `SessionApi::fork_session` 走了 trait 缺省实现）；而 `ForkError::Persistence` 是**真实失败**：
//! 能力在，这次操作没成功。把它说成能力缺失会让调用方误以为降级就能绕过，也让运维看不到故障。
//! 因此持久化失败映射成 [`AgentCoordinationError::Internal`]，`detail` 保留上游原因——桩实现与
//! 真实的持久化故障因此可以区分。其余分叉错误走 `crate::error::fork_error` 的统一映射
//! （源会话不存在、锚点不存在、入参非法）。
//!
//! # 本层没有落点的能力
//!
//! - **隔离工作区**：fork 默认不隔离，子代理沿用父会话的工作目录；只有派发显式请求隔离时才建
//!   临时工作区。本任务不做工作区步骤，因此结果里的 `workspace_path` 与 `workspace_branch` 恒为
//!   `None`，不得据此认为隔离已经生效；
//!   TODO(worktree-isolation): 真实的隔离工作副本随 `session-worktree` 的实现接进来，见设计 N1。
//! - **轮次上限**：与后台形态一样，[`DispatchPlan::max_turns`] 没有可施加的位置；
//! - **父会话请求快照**：系统提示、工具面与模型目前取自定义层（调用方显式覆盖优先），还没有
//!   从父会话的 `RequestContext` 推导，因此与父会话的前缀**只是语义接近、不是字节一致**。
//!   TODO(fork-prefix): 分叉后取父会话的 `RequestContext`，为子会话注册 `pre/context` 监听器
//!   （`SystemMessageEdit::Override(parent.system)` + `tools_override`），收场时注销；在那之前
//!   缓存命中不保证；
//! - **一次性 fork**：`ephemeral` 由派发层直接拒绝（[`AgentCoordinationError::EphemeralUnsupported`]），
//!   本层没有对应执行形态。TODO(ephemeral): 目标语义是「继承父上下文、同步返回正文、不产生
//!   任何持久化产物」，落地二选一——直连模型（btw 同款，不需要会话能力），或走 `run_agent`
//!   但需要「不落盘的 fork」（`ForkOptions` 没有 `disable_persistence`）；
//! - **缓存写控制**：本形态的系统提示与工具面取自定义层，与父会话前缀本就不一致，缓存无从复用；
//!   等本层改吃父会话的 `RequestContext`（系统提示与工具面）之后，「读父前缀、不写本次后缀」
//!   才需要 `CallControls.skip_cache_write` 表达，而 `AgentOptions` 没有该通道、`extras` 也不被
//!   运行时解释。TODO(fork-cache-write): 先不加字段，按路由默认值处理（每次分叉多付写缓存
//!   溢价，不影响正确性）；等模型接入层产出 `cache_control` 标记后，再按来源（`source` 为
//!   `"subagent"`）策略化，或随 ephemeral fork 端口一并暴露；
//! - **普通会话创建**：本形态不调 `create_session`，子会话完全由分叉产生。
//!
//! # 失败约定
//!
//! 分叉、登记与运行提交各自经 `crate::error` 的唯一翻译点映射；`detail` 是上游原文，按
//! `crate::error` 的模块规则只留在进程内错误对象里（“端口反悔”与“父链接不一致”那两处固定
//! 文案是本层对故障的定性，不是上游给出的原因）。

use std::sync::Arc;

use agent_coordination_contracts::AgentCoordinationError;
use agent_coordination_contracts::ports::{TaskError, TaskRuntimePort};
use agent_coordination_contracts::subagent::{
    BoxFuture, DispatchResult, InheritedResult, SubagentMetadataStore,
};
use agent_runtime_contracts::execution_and_scheduling::{AgentError, AgentId as RuntimeAgentId};
use agent_runtime_contracts::services::execution_and_scheduling::AgentRuntimeService;
use context_management_contracts::session::service::SessionService;
use context_management_contracts::session::{ForkMode, ForkOptions};
use core_contracts::AgentId;

use crate::subagent::background_ledger::BackgroundLedger;
use crate::subagent::execute_background::{registration, run_background, settle};
use crate::subagent::execute_sync::{SubagentExecution, record_submission};
use crate::subagent::metadata_store::record_metadata;
use crate::subagent::result::SubagentResults;
use crate::subagent::run_options::agent_options;
use crate::subagent::types::DispatchPlan;

/// 分叉之后登记被拒时的固定 `detail`，与同一条 WARN 正文一致：它必须说明分叉仍然在场。
const REFUSED_REGISTRATION_AFTER_FORK_DETAIL: &str = "the task runtime refused a registration it had reported as available after the session was forked; the forked child session is left behind";

/// 父链接与请求不一致时的固定 `detail`：这是会话分叉实现的违约，不是调用方的入参问题。
const MISMATCHED_PARENT_DETAIL: &str =
    "the session fork reported a parent session that differs from the requested one";

/// 分叉前读不到父会话状态时的固定 `detail`：失败关闭，不猜“大概可以继承”。
const PARENT_STATUS_UNAVAILABLE_DETAIL: &str =
    "the parent session status could not be read; the inherited fork was not attempted";

/// 继承型 fork：分叉父会话 → 登记任务 → 提交运行 → 立即返回。
///
/// 四个上游依赖以 `Arc` 共享（服务槽不是 `Clone`）。会话服务同时是分叉入口：宿主在这里缺席时
/// 装配阶段就已经失败（它是必需依赖），因此本形态只在派发时检查任务运行时。构造一次即可复用
/// 任意多次派发，本结构内部无可变状态。
pub struct InheritedExecution {
    /// 代理运行时服务：受理分叉会话上的后台输入。
    runtime: Arc<AgentRuntimeService>,
    /// 会话服务：`fork_session` 的入口，子会话由它从父会话分叉产生。
    session: Arc<SessionService>,
    /// 任务运行时端口：登记、回报进度、结算与终止后台任务。
    task_runtime: Arc<dyn TaskRuntimePort>,
    /// 结果层：把这次运行的 submission 标识写回台账。
    results: Arc<dyn SubagentResults>,
    /// 后台监控台账：受理成功后由它等待终态并结算任务与派发记录。
    ledger: Arc<BackgroundLedger>,
    /// 元数据存储：分叉出的子会话标识定稿之后、提交运行之前把这次派发的元数据落盘。
    metadata: Arc<dyn SubagentMetadataStore>,
}

impl InheritedExecution {
    /// 用运行时、会话服务、任务运行时端口、结果层、后台监控台账与元数据存储构造继承型执行。
    ///
    /// 会话服务是必需依赖，不再有“宿主没有注入分叉服务”的可选分支：分叉能力缺席由
    /// `SessionApi::fork_session` 返回 `ForkError::Unsupported` 表达。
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

    /// 分叉之后失败时把记录迁回计划标识，交给协调器按它手里的标识结算失败。
    ///
    /// 迁移本身没有失败路径；已经迁回时什么也不做。失败结算由协调器统一完成，本层不重复写
    /// 终态——台账的终态归属只在一个地方决定。
    async fn restore_planned_key(&self, plan: &mut DispatchPlan, planned_agent_id: &AgentId) {
        if plan.agent_id == *planned_agent_id {
            return;
        }
        self.results
            .rekey(&plan.agent_id, planned_agent_id.clone())
            .await;
        plan.agent_id = planned_agent_id.clone();
    }
}

impl SubagentExecution for InheritedExecution {
    /// 见 [`SubagentExecution::execute`] 与模块文档的步骤说明。
    fn execute<'a>(
        &'a self,
        mut plan: DispatchPlan,
    ) -> BoxFuture<'a, Result<DispatchResult, AgentCoordinationError>> {
        Box::pin(async move {
            // 1. 能力检查先于一切会话动作：被拒绝的请求不留孤儿分叉。
            if !self.task_runtime.is_available() {
                return Err(AgentCoordinationError::BackgroundUnavailable);
            }

            // 2. 父会话必须是交互式的：非交互父级（headless/SDK/cron）没有审批应答方。
            //    读不到快照就失败关闭，不猜“大概可以继承”；这一步同样先于分叉。
            let snapshot = match self.runtime.api.status(&plan.parent_session_id) {
                Ok(snapshot) => snapshot,
                Err(AgentError::NotFound) => {
                    return Err(AgentCoordinationError::SessionNotFound {
                        session_id: plan.parent_session_id.to_string(),
                    });
                }
                Err(error) => {
                    tracing::warn!(
                        code = error.code(),
                        "the parent session status could not be read before the inherited fork"
                    );
                    return Err(AgentCoordinationError::Internal {
                        detail: PARENT_STATUS_UNAVAILABLE_DETAIL.to_owned(),
                    });
                }
            };
            if !snapshot.interactive {
                return Err(AgentCoordinationError::InheritForkNotInteractive);
            }

            // 3. 分叉父会话：新会话标识就是子代理标识，本层不再另铸。
            //
            // 分叉的源是调用方所在的会话（计划里的父会话，与 `plan.caller.session_id` 同值）。
            // 继承型子代理就是子代理会话：给出 `agent_id`，转录因此落在父会话
            // 目录的 `subagents/` 下（新会话标识仍由会话服务铸造，可被直接驱动）。
            let outcome = self
                .session
                .api
                .fork_session(
                    &plan.parent_session_id,
                    ForkOptions {
                        mode: ForkMode::Clone,
                        agent_id: Some(plan.agent_id.to_string()),
                        at_anchor: None,
                        custom_title: None,
                        full: None,
                    },
                )
                .await
                .map_err(|error| crate::error::fork_error(&plan.parent_session_id, error))?;

            // 4. 父链接校验：分叉实现必须把新会话登记在请求的父会话下，否则不采信这次分叉。
            if outcome.parent_session_id != plan.parent_session_id {
                tracing::error!(
                    expected = %plan.parent_session_id,
                    actual = %outcome.parent_session_id,
                    "the session fork returned a mismatched parent session"
                );
                return Err(AgentCoordinationError::Internal {
                    detail: MISMATCHED_PARENT_DETAIL.to_owned(),
                });
            }
            let child_session_id = outcome.session_id;
            // 4.1 记录键换成子会话标识：契约要求 `InheritedResult::agent_id` 与 `SubagentTask::agent_id`
            //     都等于子会话标识。协调器在分叉之前按计划标识登记过记录，这里把记录与深度登记
            //     一起迁过去；直接的执行层调用没有记录，迁移是 no-op（见模块文档）。
            let planned_agent_id = plan.agent_id.clone();
            let child_agent_id = AgentId::from(child_session_id.as_str());
            self.results
                .rekey(&planned_agent_id, child_agent_id.clone())
                .await;
            plan.agent_id = child_agent_id;

            // 4.2 记录键定稿之后把这次派发的台账第一次落盘：文件名用的也是子会话标识。
            //     写失败只记 WARN——分叉已经发生，台账是旁路能力。
            self.results.persist_dispatch(plan.clone()).await;

            // 4.3 记录键定稿之后把这次派发的元数据落盘：文件名用的是子会话标识，与台账、结果
            //     与任务编号同一个键。写失败只记 WARN——分叉已经发生，元数据是旁路事实。
            record_metadata(self.metadata.as_ref(), &plan).await;

            // 5. 登记任务：与后台同形——归属是父会话，不是分叉出来的子会话（设计 §7.3）。
            let receipt = match self.task_runtime.register(registration(&plan)) {
                Ok(receipt) => receipt,
                // 分叉能力在场、登记却反悔：不回退同步（分叉已经发生），按真实失败报出（裁决 39）。
                Err(TaskError::Unavailable) => {
                    tracing::warn!(
                        "the task runtime refused a registration it had reported as available after the session was forked; the forked child session is left behind"
                    );
                    self.restore_planned_key(&mut plan, &planned_agent_id).await;
                    return Err(AgentCoordinationError::Task {
                        detail: REFUSED_REGISTRATION_AFTER_FORK_DETAIL.to_owned(),
                    });
                }
                Err(error) => {
                    self.restore_planned_key(&mut plan, &planned_agent_id).await;
                    return Err(crate::error::task_error(error));
                }
            };
            // 6. 回执里的输出位置不用：继承型结果没有输出字段，位置由关注方按任务台账查询；
            //    登记簿也可能本来就不建输出文件，那同样不是失败。
            let handle = receipt.handle;

            // 7. 提交运行：身份取分叉出来的会话，父代理仍是调用方。
            let mut options = agent_options(&plan);
            options.agent_id = RuntimeAgentId::from(child_session_id.as_str());
            options.parent_agent_id = Some(RuntimeAgentId::from(plan.caller.agent_id.as_str()));
            let submission =
                match run_background(&self.runtime, &plan, child_session_id.clone(), options).await
                {
                    Ok(submission) => submission,
                    Err(error) => {
                        settle(self.task_runtime.as_ref(), &handle);
                        self.restore_planned_key(&mut plan, &planned_agent_id).await;
                        return Err(error);
                    }
                };
            // 受理之后立刻把提交标识写回台账（与后台形态同一口径）。
            record_submission(self.results.as_ref(), &plan, &submission).await;
            // 8. 交给后台监控台账：等待与结算都用同一个键——分叉出来的子会话标识。
            if let Err(error) = self.ledger.track(
                Arc::clone(&self.runtime),
                Arc::clone(&self.results),
                handle.clone(),
                submission,
                plan.agent_id.clone(),
                child_session_id,
                // 等待落在分叉出来的子会话上，但派发记录属于父会话：收场按父会话定位盘上那份记录。
                plan.parent_session_id.clone(),
            ) {
                tracing::warn!(
                    agent_id = %plan.agent_id,
                    code = error.code(),
                    "the accepted inherited run could not be tracked by the background ledger"
                );
            }

            // 9. 受理即返回：子会在后台推进，父级继续工作。
            Ok(DispatchResult::Inherited(InheritedResult {
                agent_id: plan.agent_id.clone(),
                task_id: handle.task_id,
                // TODO(worktree-isolation): 默认不隔离；显式请求隔离时的隔离工作副本随
                // `session-worktree` 的实现接进来（设计 N1）。在此之前两者都是 `None`，也不假装建过。
                workspace_path: None,
                workspace_branch: None,
            }))
        })
    }
}

#[cfg(test)]
#[path = "../../tests/unit/subagent/inherited/tests.rs"]
mod tests;
