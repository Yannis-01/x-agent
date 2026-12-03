//! 使用 V2 活动槽执行并持久结算 HTTP Turn，包括重试及已批准的续跑。

use super::{ErrorCategory, KernelContext, TurnId, TurnRunOutcome, TurnRunnerError};
use crate::ServerState;
use agent_runtime_contracts::execution_and_scheduling::AgentError;
use agent_runtime_contracts::{LoopOutcome, UsageSummary};
use codeagent_plugin_agent_runtime::{
    v1::agent_loop::KernelUsage, v2::runtime::PersistentTurnReport,
};
use agent_runtime_contracts::services::execution_and_scheduling::AgentRuntimeApi;
use core_contracts::SessionId;

/// 保留原持久 Turn 的取消信号，把调度停机和 Runtime 中断合并到本次调用作用域。
/// 持久执行中断后按应用规则挂起，可通过 Turn 控制接口恢复或取消。
pub(super) async fn run_persistent(
    state: &ServerState,
    session: &SessionId,
    turn: &TurnId,
    mut context: KernelContext,
    execute: impl AsyncFnOnce(KernelContext) -> Result<TurnRunOutcome, TurnRunnerError>,
) -> Result<TurnRunOutcome, TurnRunnerError> {
    let agent_controller = state.agent_controller().ok_or(TurnRunnerError::Shutdown)?;
    agent_controller
        .run_persistent_turn(session.clone(), turn.clone(), async move |runtime_cancel| {
            let scheduler_cancel = std::mem::take(&mut context.call.cancellation_token);
            let local_cancel = context.call.cancellation_token.clone();
            let signal = async {
                tokio::select! {
                    () = runtime_cancel.cancelled() => {}
                    () = scheduler_cancel.cancelled() => {}
                }
                local_cancel.cancel();
            };
            let work = execute(context);
            tokio::pin!(work);
            let result = tokio::select! {
                biased;
                () = signal => work.await,
                result = &mut work => result,
            };
            (settlement(&result), result)
        })
        .await
        .map_err(|error| match error {
            AgentError::InstanceLimit | AgentError::QueueFull | AgentError::StaleInstance => {
                TurnRunnerError::KernelUnavailable
            }
            AgentError::RuntimeClosed | AgentError::Closing | AgentError::CancelledBeforeStart => {
                TurnRunnerError::Shutdown
            }
            error => TurnRunnerError::Runtime(error),
        })?
}

/// 从应用的结算结果提取 V2 报告。原始返回值仍交还调度器处理。
fn settlement(result: &Result<TurnRunOutcome, TurnRunnerError>) -> PersistentTurnReport {
    let (outcome, reply, usage) = match result {
        Ok(TurnRunOutcome::Completed { text, usage, .. }) => {
            (LoopOutcome::Completed, Some(text.clone()), *usage)
        }
        Ok(TurnRunOutcome::WaitingApproval(pending)) => {
            (LoopOutcome::Stopped, None, pending.usage())
        }
        Err(TurnRunnerError::Kernel(error)) => {
            let outcome = if error.category == ErrorCategory::Cancelled {
                LoopOutcome::Interrupted
            } else {
                LoopOutcome::Failed
            };
            // 持久执行器已经收回租约。需对账的副作用由应用状态阻止重放。
            (outcome, None, error.usage)
        }
        Err(TurnRunnerError::Shutdown) => (LoopOutcome::Interrupted, None, KernelUsage::default()),
        Err(_) => (LoopOutcome::Failed, None, KernelUsage::default()),
    };
    PersistentTurnReport {
        outcome,
        reply,
        // 持久内核提供 token 汇总。模型调用和工具审计由原执行账本记录。
        usage: UsageSummary {
            prompt_tokens: u64::try_from(usage.input_tokens).unwrap_or(u64::MAX),
            completion_tokens: u64::try_from(usage.output_tokens).unwrap_or(u64::MAX),
            ..UsageSummary::default()
        },
    }
}
