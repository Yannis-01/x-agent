//! 将应用持久 Turn 的结果接入 Runtime 的调度、取消和报告。

use super::*;
use core_contracts::TurnId;

/// 应用完成持久化或对账后提供本次执行的业务结果。
pub struct PersistentTurnReport {
    /// 持久化、审批等待、协作中断和失败的运行结果。
    pub outcome: LoopOutcome,
    /// 已持久提交的助手正文。
    pub reply: Option<String>,
    /// 应用执行器可以确认的本次用量。
    pub usage: UsageSummary,
}

impl AgentRuntime {
    /// 在持久会话的活动槽内执行应用回调，等执行及持久化都结算后再放行下一项。
    pub async fn run_persistent_turn<R>(
        &self,
        session_id: SessionId,
        turn_id: TurnId,
        execute: impl AsyncFnOnce(CancellationToken) -> (PersistentTurnReport, R),
    ) -> Result<R, AgentError> {
        let request = RunAgentRequest::new(
            session_id,
            Prompt::text(turn_id.as_str()),
            AgentOptions::new("persistent-turn".into(), "persistent-turn"),
        );
        self.run_hosted(request, async move |input| {
            let (turn_report, value) = execute(input.cancellation).await;
            let mut report = LoopReport::completed(
                input.runtime_id,
                input.session_id,
                input.agent_instance_id,
                input.submission_id,
                input.run_id,
            );
            report.outcome = turn_report.outcome;
            report.reply = turn_report.reply;
            report.usage = turn_report.usage;
            report.turns.push(TurnSummary {
                turn_id,
                succeeded: report.outcome == LoopOutcome::Completed,
                usage: report.usage.clone(),
                finalize_complete: true,
                ..Default::default()
            });
            (report, value)
        })
        .await
    }

    /// 获取持久会话当前代次的句柄，以便等候持久执行的报告或协作取消。
    /// 句柄中断当前执行尝试。持久 Turn 的恢复与取消由应用控制接口处理。
    pub fn persistent_handle(&self, session_id: &SessionId) -> Option<AgentHandle> {
        self.get_lane(&SessionLane {
            session_id: session_id.clone(),
            persistent: true,
        })
    }
}
