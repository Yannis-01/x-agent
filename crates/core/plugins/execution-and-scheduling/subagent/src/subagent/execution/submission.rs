//! 提交回执：把一次受理返回的 `submission_id` 写回派发台账。
//!
//! 同步、后台与继承型在 `run_agent` 返回之后各调用一次。提交标识是“这次尝试”的凭据：列表与
//! 查询据此对齐运行时里的提交，续命据此覆盖上一次运行留下的标识。
//!
//! 写失败只记一条固定告警：调用方拿到的是执行结果，台账缺一个编号是另一件事，不该把它换成一次
//! 派发失败。记录一定还在内存里（调用点就在受理之后），因此这里没有父会话参数，也不跨重启。

use crate::subagent::result::SubagentResults;

use crate::subagent::types::DispatchPlan;

/// 把一次受理返回的 submission 标识写回台账；失败只记一条固定告警。
pub(crate) async fn record_submission(
    results: &dyn SubagentResults,
    plan: &DispatchPlan,
    submission_id: &agent_runtime_contracts::execution_and_scheduling::SubmissionId,
) {
    if let Err(error) = results
        .attach_submission(&plan.agent_id, submission_id.as_str().to_owned())
        .await
    {
        agent_telemetry::event!(
            Warn,
            "the accepted submission could not be recorded in the dispatch ledger",
        );
        tracing::warn!(
            target: crate::LOG_TARGET,
            agent_id = %plan.agent_id,
            code = error.code(),
            "the accepted submission could not be recorded in the dispatch ledger"
        );
    }
}
