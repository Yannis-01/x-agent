//! 静默 fork：分叉父会话、异步受理，只保留内存记录。
//!
//! 静默 fork 与继承型 fork 共用「分叉父会话 + 提交运行」的骨架，差别只在**持久化与通知**：
//! 不写 `agent-<id>.meta.json`、不登记任务、不发 `task_notification`、不写派发台账文件。派发
//! 记录只留在内存里，因此 [`crate::subagent::Subagent::list_subagents`] 看不到它，但
//! [`crate::subagent::Subagent::wait_subagents`] 与
//! [`crate::subagent::Subagent::terminate`] 仍按 `agent_id` 工作——对外仍是一套接口。
//!
//! # 步骤（顺序固定）
//!
//! 1. **父会话必须是交互式的**：与继承型同理，非交互父级派生出的 fork 没有审批应答方。
//!    会话不存在返回 `SessionNotFound`；其余读失败按内部失败报出（失败关闭）。
//! 2. `fork_session(父会话, ForkOptions { mode: Clone, agent_id: Some(计划标识) })`：新会话标识
//!    就是子代理标识。失败映射与继承型一致（`ForkError::Unsupported` 是能力缺口）。
//! 3. **校验父链接**：`ForkOutcome.parent_session_id` 必须等于计划里的父会话，否则按内部失败
//!    报出且不提交运行。
//! 4. **记录换键**：把内存记录迁到子会话标识上，此后等待、终止与结果查询都用同一个键。
//! 5. **不写盘**：不调 `persist_dispatch`（静默记录没有磁盘副本）、不调 `record_metadata`、
//!    不登记任务。
//! 6. 提交运行并立即返回 [`DispatchResult::SilentFork`]；受理之后由
//!    [`BackgroundLedger::track_silent`] 等终态并把结果写回内存记录。
//!
//! # 本层没有落点的能力
//!
//! - **隔离工作区**：与继承型同口径，`SilentFork` 暂不处理 `isolation`；
//!   TODO(worktree-isolation): 隔离工作副本落地后按 `IsolationMode::Worktree` 建临时工作区；
//! - **轮次上限**：`DispatchPlan::max_turns` 与继承型一样没有可施加的位置；
//! - **父会话请求快照**：系统提示、工具面与模型取自定义层（调用方显式覆盖优先），
//!   与父会话前缀只是语义接近（TODO(fork-prefix)）；
//! - **不落盘 fork**：静默 fork 仍会建子会话并写转录。TODO(silent-inherit): 真正的「不留痕」
//!   需要 `ForkOptions` 的「不落盘分叉」，该类型在外部契约仓 CodeAgentContracts，本仓不能改。
//!
//! # 失败约定
//!
//! 分叉与运行提交经 `crate::error` 的唯一翻译点映射；分叉之后失败会留下孤儿会话（分叉不可
//! 撤销），与继承型同一口径。

use std::sync::Arc;

use agent_coordination_contracts::AgentCoordinationError;
use agent_coordination_contracts::subagent::{BoxFuture, DispatchResult, SilentForkResult};
use agent_runtime_contracts::execution_and_scheduling::{AgentError, AgentId as RuntimeAgentId};
use agent_runtime_contracts::services::execution_and_scheduling::AgentRuntimeService;
use context_management_contracts::session::service::SessionService;
use context_management_contracts::session::{ForkMode, ForkOptions};
use core_contracts::AgentId;

use crate::subagent::background_ledger::BackgroundLedger;
use crate::subagent::execute_background::run_background;
use crate::subagent::execute_sync::{SubagentExecution, record_submission};
use crate::subagent::run_options::agent_options;
use crate::subagent::result::SubagentResults;
use crate::subagent::types::DispatchPlan;

/// 父链接与请求不一致时的固定 `detail`：这是会话分叉实现的违约，不是调用方的入参问题。
const MISMATCHED_PARENT_DETAIL: &str =
    "the session fork reported a parent session that differs from the requested one";

/// 分叉前读不到父会话状态时的固定 `detail`：失败关闭，不猜“大概可以继承”。
const PARENT_STATUS_UNAVAILABLE_DETAIL: &str =
    "the parent session status could not be read; the silent fork was not attempted";

/// 静默 fork 的执行实现：分叉父会话、提交运行并立即返回，只留内存记录。
///
/// 不接元数据存储与任务运行时：这个形态既不写 meta 也不登记任务。会话服务是必需依赖。
pub struct SilentForkExecution {
    /// 代理运行时服务：受理分叉会话上的输入、等待终态。
    runtime: Arc<AgentRuntimeService>,
    /// 会话服务：`fork_session` 的入口。
    session: Arc<SessionService>,
    /// 结果层：换键与提交标识写回内存记录。
    results: Arc<dyn SubagentResults>,
    /// 后台监控台账：受理后由它的无任务监视等终态并写回内存记录。
    ledger: Arc<BackgroundLedger>,
}

impl SilentForkExecution {
    /// 用运行时、会话服务、结果层与监控台账构造静默 fork 执行。
    pub fn new(
        runtime: Arc<AgentRuntimeService>,
        session: Arc<SessionService>,
        results: Arc<dyn SubagentResults>,
        ledger: Arc<BackgroundLedger>,
    ) -> Self {
        Self {
            runtime,
            session,
            results,
            ledger,
        }
    }
}

impl SubagentExecution for SilentForkExecution {
    /// 见 [`SubagentExecution::execute`] 与模块文档的步骤说明。
    fn execute<'a>(
        &'a self,
        mut plan: DispatchPlan,
    ) -> BoxFuture<'a, Result<DispatchResult, AgentCoordinationError>> {
        Box::pin(async move {
            // 1. 父会话必须是交互式的：非交互父级（headless/SDK/cron）没有审批应答方。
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
                        "the parent session status could not be read before the silent fork"
                    );
                    return Err(AgentCoordinationError::Internal {
                        detail: PARENT_STATUS_UNAVAILABLE_DETAIL.to_owned(),
                    });
                }
            };
            if !snapshot.interactive {
                return Err(AgentCoordinationError::InheritForkNotInteractive);
            }

            // 2. 分叉父会话：新会话标识就是子代理标识。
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

            // 3. 父链接校验：不一致就不采信这次分叉。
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

            // 4. 记录换键：等待、终止与结果查询都按子会话标识定位。
            let planned_agent_id = plan.agent_id.clone();
            let child_agent_id = AgentId::from(child_session_id.as_str());
            self.results
                .rekey(&planned_agent_id, child_agent_id.clone())
                .await;
            plan.agent_id = child_agent_id;

            // 5. 不写盘：静默记录没有磁盘副本，也不写 meta、不登记任务。

            // 6. 提交运行：身份取分叉出来的会话，父代理仍是调用方。
            let mut options = agent_options(&plan);
            options.agent_id = RuntimeAgentId::from(child_session_id.as_str());
            options.parent_agent_id = Some(RuntimeAgentId::from(plan.caller.agent_id.as_str()));
            let submission =
                match run_background(&self.runtime, &plan, child_session_id.clone(), options).await
                {
                    Ok(submission) => submission,
                    Err(error) => {
                        self.restore_planned_key(&mut plan, &planned_agent_id).await;
                        return Err(error);
                    }
                };
            // 受理之后把提交标识写回内存记录：wait/terminate 都按它工作。
            record_submission(self.results.as_ref(), &plan, &submission).await;
            // 交给无任务监视：等终态、写回内存记录，不发通知。
            if let Err(error) = self.ledger.track_silent(
                Arc::clone(&self.runtime),
                Arc::clone(&self.results),
                submission,
                plan.agent_id.clone(),
                child_session_id,
                plan.parent_session_id.clone(),
            ) {
                tracing::warn!(
                    agent_id = %plan.agent_id,
                    code = error.code(),
                    "the accepted silent fork could not be tracked by the background ledger"
                );
            }

            Ok(DispatchResult::SilentFork(SilentForkResult {
                agent_id: plan.agent_id,
            }))
        })
    }
}

impl SilentForkExecution {
    /// 提交运行失败时把记录迁回计划标识，交给协调器按它手里的标识结算失败。
    ///
    /// 迁移本身没有失败路径；已经迁回时什么也不做。失败结算由协调器统一完成。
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
