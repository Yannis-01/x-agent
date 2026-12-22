//! 派发链路里隔离工作副本的三处动作：能力检查、建立、收尾。
//!
//! 四种执行形态共用这一份：先检查（早于建会话与分叉），子会话建好后建立，运行收场后收尾。
//! 三处都只在计划显式请求隔离（[`DispatchPlan::isolation`]）时才做事——默认不隔离，未请求隔离的
//! 派发不会碰任何工作副本。
//!
//! # 顺序
//!
//! 1. [`ensure_available`] 必须在**任何会话动作之前**：宿主没有隔离能力时请求隔离的派发被直接
//!    拒绝，不能先建出子会话（或分叉）再发现，那会留下一个没有隔离、也没有人认领的会话；
//! 2. [`provision`] 在子会话建好之后：副本的基准目录由该会话当时的工作目录决定；
//! 3. [`release`] 在运行收场之后，或运行**没有开始**的失败路径上：没建立过副本时是空操作。
//!
//! # 失败口径
//!
//! 建立失败按派发失败报出，不回退共享工作目录；收尾失败只记诊断——它发生在运行终态之后，不能
//! 反过来改写已经成立的派发结果。两种失败的日志都只带子会话标识与稳定错误码，不带路径。

use std::sync::Arc;

use core_contracts::SessionId;
use subagent_contracts::{SubagentError, SubagentWorkspacePort, WorkspaceLease, WorkspaceRelease};

use crate::subagent::types::DispatchPlan;

/// 请求隔离而宿主没有这项能力时的固定 `detail`：能力缺口，不是本次请求的入参问题。
pub(crate) const ISOLATION_UNAVAILABLE: &str =
    "isolation was requested but this host provides no isolation workspace";

/// 请求了隔离而端口不可用时拒绝派发；未请求隔离时永远放行。
///
/// 调用点固定在建会话/分叉之前，理由见模块文档。
pub(crate) fn ensure_available(
    plan: &DispatchPlan,
    workspace: &Arc<dyn SubagentWorkspacePort>,
) -> Result<(), SubagentError> {
    if plan.isolation.is_none() || workspace.is_available() {
        return Ok(());
    }
    Err(SubagentError::Internal {
        detail: ISOLATION_UNAVAILABLE.to_owned(),
    })
}

/// 为子会话建立工作副本；未请求隔离时返回 `None`。
///
/// 建立失败按派发失败报出：一次请求了隔离的运行不能悄悄落在共享工作目录里。
pub(crate) async fn provision(
    plan: &DispatchPlan,
    workspace: &Arc<dyn SubagentWorkspacePort>,
    session_id: &SessionId,
) -> Result<Option<WorkspaceLease>, SubagentError> {
    if plan.isolation.is_none() {
        return Ok(None);
    }
    workspace.create(session_id).await.map(Some)
}

/// 收尾一份工作副本；没有副本时什么也不做。
///
/// 结局只有“删除”和“保留”两种，收尾失败也只记诊断：运行已经收场，目录状态留给陈旧清理或
/// 用户处理，不在这里制造第二个结论。
pub(crate) async fn release(
    workspace: &Arc<dyn SubagentWorkspacePort>,
    lease: Option<WorkspaceLease>,
) {
    let Some(lease) = lease else {
        return;
    };
    match workspace.release(&lease).await {
        Ok(WorkspaceRelease::Removed) => {
            agent_telemetry::event!(
                Info,
                "the isolation worktree was removed after the run settled",
            );
            tracing::info!(
                target: crate::LOG_TARGET,
                agent_id = %lease.session_id,
                "the isolation worktree was removed after the run settled"
            )
        }
        Ok(WorkspaceRelease::Kept) => {
            agent_telemetry::event!(
                Info,
                "the isolation worktree was kept because it still has uncommitted or unmerged changes",
            );
            tracing::info!(
                target: crate::LOG_TARGET,
                agent_id = %lease.session_id,
                "the isolation worktree was kept because it still has uncommitted or unmerged changes"
            )
        }
        Err(error) => {
            agent_telemetry::event!(
                Warn,
                "the isolation worktree could not be released after the run settled",
            );
            tracing::warn!(
                target: crate::LOG_TARGET,
                agent_id = %lease.session_id,
                code = error.code(),
                "the isolation worktree could not be released after the run settled"
            )
        }
    }
}
