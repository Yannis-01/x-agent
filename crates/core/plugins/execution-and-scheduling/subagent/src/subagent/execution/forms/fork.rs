//! 两种 fork 执行：可跟踪的继承型与不落盘的静默型，共用同一条分叉骨架。
//!
//! 两者的业务差别只有三件事，骨架完全一致：**能力检查**（继承型要求任务运行时，缺了在分叉之前
//! 拒绝；静默型不需要）、**持久化**（继承型写派发台账、写 `agent-<id>.meta.json`、登记任务；静默
//! 型什么都不写）、**收场归属**（继承型的终态由任务登记簿与台账共同承载，静默型只写内存记录）。
//! 差异收在 `ForkPolicy` 里，骨架只写一遍：父会话交互性检查 → `fork_session` → 父链接校验 →
//! 记录换键 → 提交运行 → 交给在途 activation 表。
//!
//! 骨架单独写一遍而不是两个文件各抄一份，是因为分叉后的每一步都**不可回滚**：分叉出来的子会话
//! 删不掉，记录换键之后再失败要按原标识结算。两份实现迟早会在“哪一步先做、失败时迁回哪个键”上
//! 分叉，而这类顺序错误只会在竞态里露头。
//!
//! # 步骤（顺序固定）
//!
//! 1. **先查能力，再做任何会话动作**：继承型在任务运行时不可用时直接返回
//!    [`SubagentError::BackgroundUnavailable`]。这一步必须先于分叉，否则一次注定被拒的
//!    请求会留下孤儿会话——会话分叉不可撤销，孤儿比失败更难收拾。静默型没有这项检查：它不登记
//!    任务，也就不依赖任务运行时。
//! 2. **父会话必须是交互式的**：`AgentRuntimeService::status(父会话)` 的快照带受理时解析出的
//!    交互语义。`false`（headless/SDK/cron 父级）返回
//!    [`SubagentError::InheritForkNotInteractive`]；会话不存在返回 `SessionNotFound`；
//!    其余读失败返回 `Internal`（失败关闭，不猜“大概可以继承”）。这一步同样先于分叉：非交互父级
//!    派生出的 fork 没有审批应答方，先分叉只会留下孤儿会话。
//! 3. `fork_session(父会话, ForkOptions { mode: Clone, agent_id: Some(计划标识), at_anchor: None,
//!    custom_title: None, full: None, disable_persistence })`：在最新消息处分叉、不设自定义标题、
//!    只复制可达消息。`disable_persistence` 由形态决定：继承型 `false`（子代理的终态与正文要能按
//!    会话回溯），静默型 `true`（子会话只存在于内存，不写转录与 init 条目）。返回的新会话标识
//!    就是子代理标识，本层不再另外铸造。
//!
//!    `agent_id` **给出即表示子代理形态**：转录落在父会话目录的
//!    `subagents/agent-{子会话标识}.jsonl` 下（文件名用子会话标识，保证按会话 ID 两级反查），
//!    值本身随 `session/created` 的 `agentId` 参数透传。新会话标识由会话服务铸造并登记，因此它
//!    仍然可被会话服务直接驱动——形态只决定落盘位置。
//! 4. **校验父链接**：`ForkOutcome.parent_session_id` 必须等于计划里的父会话；不一致是实现方
//!    违约，返回 [`SubagentError::Internal`] 并且**不登记任务、不提交运行**。此时分叉
//!    出来的会话已经存在（不可回滚），但它不被本层采信。随后立刻**记录换键**：契约要求
//!    [`InheritedResult::agent_id`] 与 [`SubagentTask::agent_id`](crate::subagent::SubagentTask)
//!    都等于子会话标识，而协调器在分叉之前按计划标识登记过记录，这里把记录与深度登记一起迁过去；
//!    直接的执行层调用没有记录，迁移是 no-op。
//! 5. **持久化（仅继承型）**：换键之后才写派发台账与元数据，盘上的文件名因此一定是最终的子会话
//!    标识。写失败只记 WARN——分叉已经发生，台账与元数据都是旁路能力。
//! 6. **登记任务（仅继承型）**：与后台形态同一份 `TaskRegistration`——`owner_session_id` 是
//!    **父会话**（登记簿的 `owner`），`parent_session_id` 与 `root_session_id` 同样是父会话。
//!    **不**把分叉出来的子会话塞进归属字段：那会把 `task.*` 事件发到子会话上、让关闭父会话清不掉
//!    它（设计 §7.3）。分叉已经发生说明能力在场，此后端口再报 `Unavailable` **不再降级**
//!    （裁决 39）：记一条固定 WARN，并以 [`SubagentError::Task`] 报出，`detail` 明写
//!    分叉出来的子会话仍然存在。
//! 7. 登记回执里的输出位置**丢弃**：继承型结果的载荷没有输出字段（位置随任务台账查询），登记簿
//!    也可能本来就不建输出文件，那不是失败。句柄一给出就把这次运行登记进进度上报表
//!    （[`SubagentProgress`]），必须在 `run_agent` 之前；起步失败的分支在返回之前删除表项。
//! 8. **提交运行**：代理身份取分叉出来的会话标识，`parent_agent_id` 取调用方代理标识；轮次上限
//!    随 `RunAgentRequest.limits` 交给 Runtime 的 Loop（与后台共用 `run_background`）。受理之后
//!    立刻把回执里的 `submission_id` 写回台账（与后台形态同一口径），写台账失败只记 WARN。
//! 9. **交给在途 activation 表**：继承型走 [`Activations::track`]（等终态、结算任务与派发记录），
//!    静默型走 [`Activations::track_silent`]（只写内存记录）。台账已关闭时只记 WARN：运行
//!    已经受理，写不进监控不该把一次成功受理报成失败。
//! 10. 立即返回：继承型给 [`DispatchResult::Inherited`]，静默型给 [`DispatchResult::SilentFork`]。
//!     两者都**不等待** `wait_submission`。
//!
//! # 分叉之后的失败会留下孤儿会话
//!
//! 分叉成功之后，子会话已经真实存在。此后**任何**失败——父链接不一致、登记被拒、运行提交失败
//! ——都不会删除它：分叉不可撤销，回滚属于会话生命周期（后续任务）的职责，本层只能把真实错误
//! 报出去。失败路径上本层只做一件事：把记录与深度登记**迁回计划标识**
//! （`ForkExecution::restore_planned_key`），让协调器按它手里的标识完成失败结算，台账里因此不会
//! 留下一条没人认领的记录。
//!
//! # 静默型的“静默”边界
//!
//! 静默 fork 不写 `agent-<id>.meta.json`、不登记任务、不发 `task_notification`、不写派发台账文件。
//! 记录只留在内存里，因此 [`crate::subagent::Subagent::list_subagents`] 看不到它，但
//! [`crate::subagent::Subagent::wait_subagents`] 与
//! [`crate::subagent::Subagent::terminate`] 仍按 `agent_id` 工作——对外仍是一套接口。
//!
//! # 隔离工作副本
//!
//! 分叉默认不隔离，子代理沿用父会话的工作目录。派发显式请求隔离（[`DispatchPlan::isolation`]）
//! 时：能力检查先于分叉；分叉出来的子会话建好之后为它建立副本，运行收场（完成、失败或被终止）
//! 后由在途 activation 表收尾——没有未提交变更就删除，有变更就保留。结果里的
//! [`InheritedResult::workspace_path`] 与 `workspace_branch` 因此只有请求隔离时才有值，两字段
//! 同时有值或同时为 `None`。建立失败按派发失败报出，不回退共享工作目录；运行**没有开始**的失败
//! 路径由本层自己收尾，不留无人认领的目录。
//!
//! # 本层没有落点的能力
//!
//! - **父会话请求快照**：系统提示、工具面与模型目前取自定义层（调用方显式覆盖优先），还没有
//!   从父会话的 `RequestContext` 推导，因此与父会话的前缀**只是语义接近、不是字节一致**。
//!   TODO(fork-prefix): 分叉后取父会话的 `RequestContext`，为子会话注册 `pre/context` 监听器
//!   （`SystemMessageEdit::Override(parent.system)` + `tools_override`），收场时注销；在那之前
//!   缓存命中不保证。
//! - **一次性 fork**：`ephemeral` 由派发层直接拒绝（`SubagentError::EphemeralUnsupported`），
//!   本层没有对应执行形态。TODO(ephemeral): 目标语义是「继承父上下文、同步返回正文、不产生任何
//!   持久化产物」，落地二选一——直连模型（btw 同款，不需要会话能力），或走 `run_agent` 并接上
//!   `ForkOptions::disable_persistence`（契约已提供「不落盘 fork」，见 `silent-inherit`）。
//! - **缓存写控制**：本形态的系统提示与工具面取自定义层，与父会话前缀本就不一致，缓存无从复用；
//!   等本层改吃父会话的 `RequestContext`（系统提示与工具面）之后，「读父前缀、不写本次后缀」才
//!   需要 `CallControls.skip_cache_write` 表达，而 `AgentOptions` 没有该通道、`extras` 也不被
//!   运行时解释。TODO(fork-cache-write): 先不加字段，按路由默认值处理（每次分叉多付写缓存溢价，
//!   不影响正确性）；等模型接入层产出 `cache_control` 标记后，再按来源（`source` 为
//!   `"subagent"`）策略化，或随 ephemeral fork 端口一并暴露。
//! - **普通会话创建**：本形态不调 `create_session`，子会话完全由分叉产生。
//! - **不落盘 fork（静默型）**：静默 fork 已接上 `ForkOptions::disable_persistence`：子会话只存在
//!   于内存，不写转录与 init 条目，进程结束即消失，也不出现在按转录枚举的会话列表里。代价是
//!   读不回完整正文（没有子会话转录），结果只能拿到 `RESULT_MAX_CHARS` 截断的摘要
//!   （`TODO(silent-result-summary)`）。
//!
//! # 为什么分叉失败的类型决定调用方该做什么
//!
//! [`SubagentError::BackgroundUnavailable`] 的语义是“本宿主没有这项能力”，调用方据此
//! 知道换宿主或换形态才有意义。`ForkError::Unsupported` 正是这种情况（宿主实现的
//! `SessionApi::fork_session` 走了 trait 缺省实现）；而 `ForkError::Persistence` 是**真实失败**：
//! 能力在，这次操作没成功。把它说成能力缺失会让调用方误以为降级就能绕过，也让运维看不到故障。
//! 因此持久化失败映射成 [`SubagentError::Internal`]，`detail` 保留上游原因——桩实现与
//! 真实的持久化故障因此可以区分。其余分叉错误走 `crate::error::fork_error` 的统一映射
//! （源会话不存在、锚点不存在、入参非法）。
//!
//! # 失败约定
//!
//! 分叉、登记与运行提交各自经 `crate::error` 的唯一翻译点映射；`detail` 是上游原文，按
//! `crate::error` 的模块规则只留在进程内错误对象里（“端口反悔”与“父链接不一致”那两处固定文案是
//! 本层对故障的定性，不是上游给出的原因）。

use std::path::PathBuf;
use std::sync::Arc;

use agent_runtime_contracts::execution_and_scheduling::{
    AgentError, AgentId as RuntimeAgentId, SubmissionId,
};
use agent_runtime_contracts::services::execution_and_scheduling::AgentRuntimeService;
use context_management_contracts::session::service::SessionService;
use context_management_contracts::session::{ForkMode, ForkOptions};
use core_contracts::{AgentId, SessionId};
use subagent_contracts::SubagentError;
use subagent_contracts::ports::{TaskError, TaskRuntimePort};
use subagent_contracts::subagent::{
    BoxFuture, DispatchResult, InheritedResult, SilentForkResult, SubagentForm,
    SubagentMetadataStore,
};
use subagent_contracts::{SubagentWorkspacePort, WorkspaceLease};

use crate::subagent::execution::SubagentExecution;
use crate::subagent::execution::activation::{Activations, SilentRun, TrackedRun};
use crate::subagent::execution::forms::background::run_background;
use crate::subagent::execution::isolation;
use crate::subagent::execution::options::agent_options;
use crate::subagent::execution::submission::record_submission;
use crate::subagent::execution::task::cancel::cancel_hook;
use crate::subagent::execution::task::progress::{InFlightRun, SubagentProgress};
use crate::subagent::execution::task::round;
use crate::subagent::result::SubagentResults;
use crate::subagent::result::metadata::record_metadata;
use crate::subagent::types::DispatchPlan;

/// 分叉之后登记被拒时的固定 `detail`，与同一条 WARN 正文一致：它必须说明分叉仍然在场。
const REFUSED_REGISTRATION_AFTER_FORK_DETAIL: &str = "the task runtime refused a registration it had reported as available after the session was forked; the forked child session is left behind";

/// 父链接与请求不一致时的固定 `detail`：这是会话分叉实现的违约，不是调用方的入参问题。
///
/// 两种 fork 共用同一句：这是同一个违约，与调用方请求的是哪一种 fork 无关。
const MISMATCHED_PARENT_DETAIL: &str =
    "the session fork reported a parent session that differs from the requested one";

/// 分叉前读不到父会话状态时的固定 `detail`：失败关闭，不猜“大概可以继承”。
const PARENT_STATUS_UNAVAILABLE_DETAIL: &str =
    "the parent session status could not be read; the fork was not attempted";

/// 这次 fork 要不要把结果持久化并登记任务。
///
/// 差异只有两项，抽象成两种取值而不是若干个 `bool`：两个布尔位会组合出四种取值，其中两种没有
/// 意义（例如“写台账但不登记任务”），而它们在下一次改动里很容易被真的构造出来。
enum ForkPolicy {
    /// 可跟踪的继承型：登记任务、写派发台账与元数据，结果带任务编号。
    Tracked {
        /// 任务运行时端口：能力检查、登记与起步失败的结算都经它。
        task_runtime: Arc<dyn TaskRuntimePort>,
        /// 进度上报表：任务登记之后、提交运行之前登记这次运行，让轮次事件能写进任务登记簿。
        progress: Arc<SubagentProgress>,
        /// 元数据存储：分叉出的子会话标识定稿之后、提交运行之前落盘。
        metadata: Arc<dyn SubagentMetadataStore>,
    },
    /// 静默 fork：不登记任务、不写盘，只留内存记录。
    Silent {
        /// 在途运行表：静默型没有任务可报进度，但权限改写要按它判断这次运行有没有答复方。
        progress: Arc<SubagentProgress>,
    },
}

/// fork 执行：分叉父会话 →（可选）登记任务 → 提交运行 → 立即返回。
///
/// 上游依赖以 `Arc` 共享（服务槽不是 `Clone`）；会话服务是必需依赖，分叉能力缺席由
/// `SessionApi::fork_session` 返回 `ForkError::Unsupported` 表达。构造一次即可复用任意多次派发，
/// 本结构内部无可变状态。
pub struct ForkExecution {
    /// 代理运行时服务：读父会话状态、受理分叉会话上的后台输入。
    runtime: Arc<AgentRuntimeService>,
    /// 会话服务：`fork_session` 的入口，子会话由它从父会话分叉产生。
    session: Arc<SessionService>,
    /// 结果层：换键、提交标识写回与失败迁移都经它。
    results: Arc<dyn SubagentResults>,
    /// 在途 activation 表：受理后由它等终态并结算（继承型结算任务与记录，静默型只写内存记录）。
    ledger: Arc<Activations>,
    /// 隔离工作副本端口：请求隔离时为分叉出的子会话建副本，收尾交给在途 activation 表。
    workspace: Arc<dyn SubagentWorkspacePort>,
    /// 这次 fork 的持久化与收场口径。
    policy: ForkPolicy,
}

impl ForkExecution {
    /// 构造可跟踪的继承型执行：登记任务、写台账与元数据。
    ///
    /// 会话服务是必需依赖，不再有“宿主没有注入分叉服务”的可选分支：分叉能力缺席由
    /// `SessionApi::fork_session` 返回 `ForkError::Unsupported` 表达。进度上报表与后台形态共用
    /// 同一份：两种形态的轮次事件看起来一样，登记表也只该有一张。`workspace` 是隔离工作副本
    /// 端口，宿主没有这项能力时注入
    /// [`DisabledWorkspace`](subagent_contracts::DisabledWorkspace)。
    #[allow(clippy::too_many_arguments)]
    pub fn tracked(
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
            results,
            ledger,
            workspace,
            policy: ForkPolicy::Tracked {
                task_runtime,
                progress,
                metadata,
            },
        }
    }

    /// 构造静默 fork 执行：分叉父会话、提交运行、只留内存记录。
    ///
    /// 不接元数据存储与任务运行时：这个形态既不写 meta 也不登记任务。进度上报表仍要注入——它同时
    /// 是在途运行表，权限改写按它判断这次运行有没有审批答复方（静默型没有任务句柄，轮次不上报）。
    /// 隔离工作副本仍然生效：请求隔离时建立副本，运行收场后由无任务监视收尾。
    pub fn silent(
        runtime: Arc<AgentRuntimeService>,
        session: Arc<SessionService>,
        results: Arc<dyn SubagentResults>,
        ledger: Arc<Activations>,
        progress: Arc<SubagentProgress>,
        workspace: Arc<dyn SubagentWorkspacePort>,
    ) -> Self {
        Self {
            runtime,
            session,
            results,
            ledger,
            workspace,
            policy: ForkPolicy::Silent { progress },
        }
    }

    /// 父会话必须是交互式的：非交互父级（headless/SDK/cron）没有审批应答方。
    ///
    /// 读不到快照就失败关闭，不猜“大概可以继承”。这一步必须先于分叉（见模块文档第 2 步）。
    async fn ensure_interactive(&self, plan: &DispatchPlan) -> Result<(), SubagentError> {
        let snapshot = match self.runtime.api.status(&plan.parent_session_id) {
            Ok(snapshot) => snapshot,
            Err(AgentError::NotFound) => {
                return Err(SubagentError::SessionNotFound {
                    session_id: plan.parent_session_id.to_string(),
                });
            }
            Err(error) => {
                agent_telemetry::event!(
                    Warn,
                    "the parent session status could not be read before the fork",
                );
                tracing::warn!(
                    target: crate::LOG_TARGET,
                    code = error.code(),
                    "the parent session status could not be read before the fork"
                );
                return Err(SubagentError::Internal {
                    detail: PARENT_STATUS_UNAVAILABLE_DETAIL.to_owned(),
                });
            }
        };
        if !snapshot.interactive {
            return Err(SubagentError::InheritForkNotInteractive);
        }
        Ok(())
    }

    /// 分叉父会话、校验父链接，并把派发记录迁到子会话标识上。
    ///
    /// 返回分叉之前铸造的计划标识（失败时迁回它）与分叉出来的子会话标识。三步的顺序不可换：
    /// 先分叉才知道子会话，先校验父链接才采信这次分叉，先换键才能让后面的落盘与提交落在同一个
    /// 键上（见模块文档第 3、4 步）。
    async fn fork_child(
        &self,
        plan: &mut DispatchPlan,
    ) -> Result<(AgentId, SessionId), SubagentError> {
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
                    // 继承型要能按会话回溯终态与正文，因此落盘；静默型不写会话文件，子会话只
                    // 存在于内存里，进程结束即消失。
                    disable_persistence: matches!(self.policy, ForkPolicy::Silent { .. }),
                },
            )
            .await
            .map_err(|error| crate::error::fork_error(&plan.parent_session_id, error))?;
        if outcome.parent_session_id != plan.parent_session_id {
            agent_telemetry::event!(
                Error,
                "the session fork returned a mismatched parent session"
            );
            tracing::error!(
                target: crate::LOG_TARGET,
                expected = %plan.parent_session_id,
                actual = %outcome.parent_session_id,
                "the session fork returned a mismatched parent session"
            );
            return Err(SubagentError::Internal {
                detail: MISMATCHED_PARENT_DETAIL.to_owned(),
            });
        }
        let child_session_id = outcome.session_id;
        let planned_agent_id = plan.agent_id.clone();
        let child_agent_id = AgentId::from(child_session_id.as_str());
        self.results
            .rekey(&planned_agent_id, child_agent_id.clone())
            .await;
        plan.agent_id = child_agent_id;
        Ok((planned_agent_id, child_session_id))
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

    /// 提交一次分叉会话上的后台输入：身份取子会话，父代理仍是调用方。
    ///
    /// 两种形态共用：它们只差子会话标识的来源，提示词、插队语义与交互式语义完全一致。
    async fn submit(
        &self,
        plan: &DispatchPlan,
        child_session_id: &SessionId,
    ) -> Result<SubmissionId, SubagentError> {
        let mut options = agent_options(plan);
        options.agent_id = RuntimeAgentId::from(child_session_id.as_str());
        options.parent_agent_id = Some(RuntimeAgentId::from(plan.caller.agent_id.as_str()));
        run_background(&self.runtime, plan, child_session_id.clone(), options).await
    }

    /// 继承型的收场：落盘 → 登记任务 → 提交 → 交给监控台账。
    ///
    /// 任何一步失败都把记录迁回计划标识再返回，理由见模块文档“分叉之后的失败会留下孤儿会话”；
    /// 运行没有开始的失败路径还会删除进度表项并收尾已经建立的工作副本——它没有被任何运行使用，
    /// 不能留在盘上无人认领。
    #[allow(clippy::too_many_arguments)]
    async fn finish_tracked(
        &self,
        mut plan: DispatchPlan,
        planned_agent_id: AgentId,
        child_session_id: SessionId,
        lease: Option<WorkspaceLease>,
        task_runtime: &Arc<dyn TaskRuntimePort>,
        progress: &Arc<SubagentProgress>,
        metadata: &Arc<dyn SubagentMetadataStore>,
    ) -> Result<DispatchResult, SubagentError> {
        // 记录键定稿之后把这次派发的台账第一次落盘：文件名用的也是子会话标识。
        self.results.persist_dispatch(plan.clone()).await;
        // 记录键定稿之后把元数据落盘：文件名与台账、结果、任务编号同一个键。写失败只记 WARN；
        // 隔离路径随之写进 `worktreePath`。
        record_metadata(
            metadata.as_ref(),
            &plan,
            lease.as_ref().map(|lease| lease.path.as_path()),
        )
        .await;

        // 登记任务：与后台同形——归属是父会话，不是分叉出来的子会话（设计 §7.3）。
        // 取消钩子让通用任务取消接口可用：停止时先中断 Run 并结算派发台账。登记走与后台形态、
        // 唤醒轮次同一份实现（[`round::register`]）。
        let cancel = cancel_hook(Arc::clone(&self.runtime), Arc::clone(&self.results), &plan);
        let receipt = match round::register(task_runtime.as_ref(), &plan, false, cancel).await {
            Ok(receipt) => receipt,
            // 分叉能力在场、登记却反悔：不回退同步（分叉已经发生），按真实失败报出（裁决 39）。
            Err(TaskError::Unavailable) => {
                agent_telemetry::event!(
                    Warn,
                    "the task runtime refused a registration it had reported as available after the session was forked; the forked child session is left behind",
                );
                tracing::warn!(
                    target: crate::LOG_TARGET,
                    "the task runtime refused a registration it had reported as available after the session was forked; the forked child session is left behind"
                );
                isolation::release(&self.workspace, lease).await;
                self.restore_planned_key(&mut plan, &planned_agent_id).await;
                return Err(SubagentError::Task {
                    detail: REFUSED_REGISTRATION_AFTER_FORK_DETAIL.to_owned(),
                    cause: Some("task.registration_refused".into()),
                });
            }
            Err(error) => {
                isolation::release(&self.workspace, lease).await;
                self.restore_planned_key(&mut plan, &planned_agent_id).await;
                return Err(crate::error::task_error(error));
            }
        };
        // 回执里的输出位置不用：继承型结果没有输出字段，位置由关注方按任务台账查询。
        let handle = receipt.handle;
        // 句柄一给出就登记在途运行：必须在 `submit` **之前**（与后台形态同一理由，见
        // `forms::background` 模块文档第 4 步）；起步失败的分支在返回之前删除表项。权限改写也按
        // 这次登记判断运行能不能等到审批答复。
        round::track(
            progress,
            &plan,
            &child_session_id,
            Some(handle.clone()),
            SubagentForm::InheritFork,
        );

        let submission = match self.submit(&plan, &child_session_id).await {
            Ok(submission) => submission,
            Err(error) => {
                round::abandon(
                    task_runtime.as_ref(),
                    progress,
                    &child_session_id,
                    Some(&handle),
                    error.cause(),
                );
                // 运行没有开始：工作副本由本层收尾。
                isolation::release(&self.workspace, lease).await;
                self.restore_planned_key(&mut plan, &planned_agent_id).await;
                return Err(error);
            }
        };
        // 受理之后立刻把提交标识写回台账（与后台形态同一口径）。
        record_submission(self.results.as_ref(), &plan, &submission).await;
        // 交给监控台账：等待与结算都用同一个键——分叉出来的子会话标识；进度表项与工作副本的收尾
        // 也都交给它——前者要在运行不再产生轮次时删，后者要在收场时才知道有没有未提交变更。台账
        // 已关闭时没有收场方，进度表项在这里删除（否则会一直留着这条没人清理的记录），副本留给
        // 陈旧清理。
        if let Err(error) = self.ledger.track(TrackedRun {
            runtime: Arc::clone(&self.runtime),
            results: Arc::clone(&self.results),
            task_runtime: Arc::clone(task_runtime),
            progress: Arc::clone(progress),
            workspace: Arc::clone(&self.workspace),
            handle: handle.clone(),
            submission,
            agent_id: plan.agent_id.clone(),
            session_id: child_session_id.clone(),
            // 等待落在分叉出来的子会话上，但派发记录属于父会话：收场按父会话定位盘上那份记录。
            parent_session: plan.parent_session_id.clone(),
            // 结果里还要用副本凭据填路径与分支，因此交一份副本。
            lease: lease.clone(),
        }) {
            progress.forget(&child_session_id);
            agent_telemetry::event!(
                Warn,
                "the accepted inherited run could not be tracked by the activations table",
            );
            tracing::warn!(
                target: crate::LOG_TARGET,
                agent_id = %plan.agent_id,
                code = error.code(),
                "the accepted inherited run could not be tracked by the activations table"
            );
        }

        // 受理即返回：子会在后台推进，父级继续工作。
        Ok(DispatchResult::Inherited(InheritedResult {
            agent_id: plan.agent_id,
            task_id: handle.task_id,
            // 请求隔离时给出真实路径与分支：父级据此去合并或清理；未请求隔离时两者都是 `None`。
            workspace_path: workspace_path(lease.as_ref()),
            workspace_branch: lease.as_ref().map(|lease| lease.branch.clone()),
        }))
    }

    /// 静默型的收场：不写盘、不登记任务，只提交并交给无任务监视。
    ///
    /// 隔离工作副本同样生效：运行没有开始就由本层收尾，开始之后交给无任务监视。分叉出来的子会话
    /// 已经存在，因此提交之前先登记在途运行（权限改写据此把它的 `Ask` 改成拒绝）；静默型没有任务
    /// 句柄，轮次只推进不上报。
    async fn finish_silent(
        &self,
        mut plan: DispatchPlan,
        planned_agent_id: AgentId,
        child_session_id: SessionId,
        lease: Option<WorkspaceLease>,
        progress: &Arc<SubagentProgress>,
    ) -> Result<DispatchResult, SubagentError> {
        progress.track(InFlightRun {
            session_id: child_session_id.clone(),
            handle: None,
            form: SubagentForm::SilentFork,
            caller: plan.caller.session_id.clone(),
            bubbles_asks: plan.bubbles_asks,
        });
        let submission = match self.submit(&plan, &child_session_id).await {
            Ok(submission) => submission,
            Err(error) => {
                progress.forget(&child_session_id);
                isolation::release(&self.workspace, lease).await;
                self.restore_planned_key(&mut plan, &planned_agent_id).await;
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
            progress: Arc::clone(progress),
            submission,
            agent_id: plan.agent_id.clone(),
            session_id: child_session_id.clone(),
            parent_session: plan.parent_session_id.clone(),
            lease,
        }) {
            progress.forget(&child_session_id);
            agent_telemetry::event!(
                Warn,
                "the accepted silent fork could not be tracked by the activations table",
            );
            tracing::warn!(
                target: crate::LOG_TARGET,
                agent_id = %plan.agent_id,
                code = error.code(),
                "the accepted silent fork could not be tracked by the activations table"
            );
        }

        Ok(DispatchResult::SilentFork(SilentForkResult {
            agent_id: plan.agent_id,
        }))
    }
}

impl SubagentExecution for ForkExecution {
    /// 见 [`SubagentExecution::execute`] 与模块文档的步骤说明。
    fn execute<'a>(
        &'a self,
        plan: DispatchPlan,
    ) -> BoxFuture<'a, Result<DispatchResult, SubagentError>> {
        Box::pin(async move {
            let mut plan = plan;
            // 1. 能力检查先于一切会话动作：被拒绝的请求不留孤儿分叉。静默型不登记任务，因此
            //    没有这项检查——它不需要任务运行时。
            if let ForkPolicy::Tracked { task_runtime, .. } = &self.policy
                && !task_runtime.is_available()
            {
                return Err(SubagentError::BackgroundUnavailable);
            }
            // 1.5 隔离能力检查同样先于分叉：分叉不可回滚，不能先造出子会话再发现宿主没有
            //     隔离能力。
            isolation::ensure_available(&plan, &self.workspace)?;
            // 2. 父会话必须可交互；同样先于分叉。
            self.ensure_interactive(&plan).await?;
            // 3. 分叉 + 4. 父链接校验与记录换键。
            let (planned_agent_id, child_session_id) = self.fork_child(&mut plan).await?;
            // 4.5 分叉出来的子会话已经存在：请求隔离时为它建立工作副本。建立失败按派发失败报出
            //     （不回退共享工作目录）；记录迁回计划标识，让协调器按手里的标识完成失败结算。
            let lease = match isolation::provision(&plan, &self.workspace, &child_session_id).await
            {
                Ok(lease) => lease,
                Err(error) => {
                    self.restore_planned_key(&mut plan, &planned_agent_id).await;
                    return Err(error);
                }
            };
            // 5–9. 收场口径由策略决定：差异只有持久化与任务登记，骨架不重复。
            match &self.policy {
                ForkPolicy::Tracked {
                    task_runtime,
                    progress,
                    metadata,
                } => {
                    self.finish_tracked(
                        plan,
                        planned_agent_id,
                        child_session_id,
                        lease,
                        task_runtime,
                        progress,
                        metadata,
                    )
                    .await
                }
                ForkPolicy::Silent { progress } => {
                    self.finish_silent(plan, planned_agent_id, child_session_id, lease, progress)
                        .await
                }
            }
        })
    }
}

#[cfg(test)]
#[path = "../../../../tests/unit/subagent/execution/forms/fork/tests.rs"]
mod tests;

/// 从工作副本凭据里取路径；没有副本（未请求隔离）时为 `None`。
///
/// 单独抽出来只为让“路径与分支同时有值、同时无值”这条契约只写一次：结果里的两个字段都从同一份
/// 凭据派生，不会出现一个有值一个为空。
fn workspace_path(lease: Option<&WorkspaceLease>) -> Option<PathBuf> {
    lease.map(|lease| lease.path.clone())
}
