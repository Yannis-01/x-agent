//! 受理操作只覆盖 Runtime 调用，不把会话选模持久化或排队等待计入受理耗时。
use super::{RunAgentReceipt, RunDisposition};
use agent_observation::{Context, current_context, in_turn, with_incoming_context};
use agent_runtime_contracts::execution_and_scheduling::AgentError;

struct Submission {
    context: Context,
    outcome: &'static str,
}

impl Drop for Submission {
    fn drop(&mut self) {
        self.context.complete(self.outcome);
    }
}

pub(super) async fn observe<F: Future<Output = Result<RunAgentReceipt, AgentError>>>(
    submit: impl FnOnce() -> F,
) -> Result<RunAgentReceipt, AgentError> {
    let Some(parent) = current_context() else {
        return submit().await;
    };
    let mut span = Submission {
        context: parent.span("agent.submit"),
        outcome: "cancelled",
    };
    span.context.record_start();
    // Runtime 在受理时复制 incoming；即使排队到 HTTP 响应之后，也保留这一次提交的父链。
    let incoming = span.context.as_incoming();
    let call = in_turn(Some(span.context.clone()), async {
        let result = submit().await;
        span.outcome = match &result {
            Ok(receipt) => record_receipt(receipt),
            Err(_) => "rejected",
        };
        result
    });
    with_incoming_context(Some(incoming), call).await
}

fn record_receipt(receipt: &RunAgentReceipt) -> &'static str {
    let (outcome, run_id) = match &receipt.disposition {
        RunDisposition::Started { run_id } => ("accepted", Some(run_id.as_str())),
        RunDisposition::Queued { .. } => ("queued", None),
    };
    // 只记录运行时回执，不记录请求中的消息、工作区或拒绝原因。
    agent_telemetry::event!(Info, "agent.submit.receipt", optional_run_id = run_id);
    tracing::info!(submission_id = %receipt.submission_id, run_id, outcome, "agent.submit.receipt");
    outcome
}

#[cfg(test)]
#[path = "../../../tests/unit/api/prompt_async/submission.rs"]
mod tests;
