//! 取消钩子：把登记簿收到的停止请求接到运行侧的中断与派发台账结算。
//!
//! 通用任务取消接口（`POST /api/v2/task/{id}/cancel`、`TaskStop` 工具）直接调用登记簿的
//! `stop`。取消融合之后，协调任务登记为 `Termination::CancelClosure`：登记簿在 `stop` 里
//! **同步**调用本模块构造的钩子，随后自己把任务结算成 `Terminated` 并发出带 `cancelled`
//! 标记的通知。
//!
//! # 钩子只做运行侧的事
//!
//! - 中断活动 Run（`abort`）并释放实例（`dispose`）——与协调插件自己的终止路径同一套动作；
//! - 把派发台账结算成 `Terminated`（摘要 `terminated by caller`）；
//! - **不写任务终态**：登记簿在调用之后立刻结算，钩子再写会与它抢同一个终态。
//!
//! # 与协调插件自己的终止路径去重
//!
//! `Subagent::terminate` 会先认领终止、再调 `TaskRuntimePort::stop`，那条路径同样会触发本钩子。
//! 钩子进入时先读派发台账：记录已 `terminating`（认领生效）或已终态时直接返回——收场由协调
//! 路径负责，避免二次中断与重复结算。
//!
//! # 同步闭包的约束
//!
//! 钩子类型是 `Arc<dyn Fn(CancelOrigin) + Send + Sync>`，没有异步上下文可依赖。真正的工作放到
//! `tokio::spawn` 里；调用点不在异步运行时里（例如同步单测）时只记 WARN 并放弃——没有运行时
//! 可以中断，谎称已取消比留下一条未中断的运行更糟。

use std::sync::Arc;

use agent_runtime_contracts::services::execution_and_scheduling::AgentRuntimeService;
use core_contracts::SessionId;
use subagent_contracts::ports::CancelHook;
use subagent_contracts::subagent::SubagentStatus;

use crate::subagent::TERMINATED_BY_CALLER;
use crate::subagent::result::{SubagentResults, record_is_terminal};
use crate::subagent::types::DispatchPlan;

/// 为一次派发构造取消钩子：中断 Run、释放实例，并结算派发台账。
///
/// `runtime` 与 `results` 按 `Arc` 共享（两者都不是 `Clone`）；`plan` 提供子代理标识与父会话。
/// 钩子可以重复调用：登记簿只会在首次 `stop` 时调用，协调路径的认领检查负责挡住重复收场。
pub(crate) fn cancel_hook(
    runtime: Arc<AgentRuntimeService>,
    results: Arc<dyn SubagentResults>,
    plan: &DispatchPlan,
) -> CancelHook {
    let agent_id = plan.agent_id.clone();
    let parent_session = plan.parent_session_id.clone();
    Arc::new(move |_origin| {
        let Ok(runtime_handle) = tokio::runtime::Handle::try_current() else {
            agent_telemetry::event!(
                Warn,
                "the cancel hook ran outside a tokio runtime; the run keeps going",
            );
            tracing::warn!(
                target: crate::LOG_TARGET,
                agent_id = %agent_id,
                "the cancel hook ran outside a tokio runtime; the run keeps going"
            );
            return;
        };
        let runtime = Arc::clone(&runtime);
        let results = Arc::clone(&results);
        let agent_id = agent_id.clone();
        let parent_session = parent_session.clone();
        runtime_handle.spawn(async move {
            // 协调层自己的终止路径已经认领收场：不重复中断，也不重复结算。
            match results.record(&parent_session, &agent_id).await {
                Ok(record) if record.terminating || record_is_terminal(&record) => return,
                Ok(_) => {}
                // 读不到记录：没有可中断的对象，也没有可结算的台账。
                Err(error) => {
                    agent_telemetry::event!(
                        Warn,
                        "the cancelled subagent has no dispatch record; nothing to interrupt",
                    );
                    tracing::warn!(
                        target: crate::LOG_TARGET,
                        agent_id = %agent_id,
                        code = error.code(),
                        "the cancelled subagent has no dispatch record; nothing to interrupt"
                    );
                    return;
                }
            }
            let session_id = SessionId::from(agent_id.as_str());
            if let Err(error) = runtime.api.abort(&session_id).await {
                agent_telemetry::event!(Warn, "the cancelled subagent's run could not be aborted");
                tracing::warn!(
                    target: crate::LOG_TARGET,
                    agent_id = %agent_id,
                    code = error.code(),
                    "the cancelled subagent's run could not be aborted"
                );
            }
            if let Err(error) = runtime.api.dispose(&session_id).await {
                agent_telemetry::event!(
                    Warn,
                    "the cancelled subagent's instance could not be disposed",
                );
                tracing::warn!(
                    target: crate::LOG_TARGET,
                    agent_id = %agent_id,
                    code = error.code(),
                    "the cancelled subagent's instance could not be disposed"
                );
            }
            if let Err(error) = results
                .notify_terminal(
                    &agent_id,
                    SubagentStatus::Terminated,
                    Some(TERMINATED_BY_CALLER),
                )
                .await
            {
                agent_telemetry::event!(
                    Warn,
                    "the cancelled subagent could not be settled in the dispatch ledger",
                );
                tracing::warn!(
                    target: crate::LOG_TARGET,
                    agent_id = %agent_id,
                    code = error.code(),
                    "the cancelled subagent could not be settled in the dispatch ledger"
                );
            }
        });
    })
}
