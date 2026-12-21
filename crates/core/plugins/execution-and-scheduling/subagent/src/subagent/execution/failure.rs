//! 运行失败的可外传原因：从提交报告提取**稳定标识**，实现只有这一份。
//!
//! # 为什么单独成模块
//!
//! 同一条失败会流向三个出口：同步形态交给调用方的 [`SubagentError::Runtime`]、
//! 异步形态结算进任务登记簿的摘要，以及失败诊断日志。三个出口各写一份“从报告里取原因”的
//! 实现，就会在同一次失败上给出不同结论——一边说 `start_failed`、一边说 `run_failed`。
//! 因此提取规则收在这里：`classify` 是唯一的分类点，[`report_cause`] 与 [`labels`] 只是
//! 把同一个分类投影成两种形状（原因码 / 日志字段）。
//!
//! # 只取标识
//!
//! 原因码只由稳定标识组成：`AgentError::code()`（如 `agent.runtime.session_create_failed`）
//! 与 `LoopError` 的 `phase`/`reason` 枚举名（如 `loop.ModelRequest/HandlerFailed`）。同一份
//! 错误里的 `message` 是上游自由文本，可能带提示词与本机路径，只留在会话转录与 agent-runtime
//! 日志里，**不**进入原因码。
//!
//! [`SubagentError::Runtime`]: subagent_contracts::SubagentError::Runtime

use agent_runtime_contracts::execution_and_scheduling::{
    AgentError, LoopError, LoopOutcome, NotProcessedReason, SubmissionOutcome,
};

/// 一次失败的稳定分类：日志与原因码共用的唯一结论。
enum FailureLabel {
    /// 循环里失败：阶段与原因的枚举名。
    Loop {
        /// 失败发生在哪个阶段。
        phase: String,
        /// 哪个原因让这一阶段失败。
        reason: String,
    },
    /// 运行没有开始（或前一运行失败导致输入未处理）时，报告顶层给出的上游稳定错误码。
    Upstream(String),
    /// 失败但报告没有记录原因；值是可外传的固定分类码。
    Unrecorded(&'static str),
}

/// 运行失败的可外传原因；成功、取消与“运行时正在关闭”都不是失败，返回 `None`。
///
/// 取值与 [`labels`] 同源，与 `forms::sync` 的 `detail` 取同一条错误：
///
/// - 已执行、结局是失败或中断：取本次运行的第一条循环错误；
/// - 前一运行失败导致输入未处理：取那次运行的第一条循环错误；
/// - 运行没有开始（`StartFailed`/`Faulted`）：这两类没有循环错误，取报告顶层第一条上游错误码；
/// - 失败却没有记录任何错误：给固定分类码（`loop.failed` / `agent.runtime.start_failed` /
///   `agent.runtime.faulted`），不编造上游原因。
///
/// `errors` 是报告顶层的上游错误（`SubmissionReport::errors`）。
pub(crate) fn report_cause(outcome: &SubmissionOutcome, errors: &[AgentError]) -> Option<String> {
    match classify(outcome, errors)? {
        FailureLabel::Loop { phase, reason } => Some(format!("loop.{phase}/{reason}")),
        FailureLabel::Upstream(code) => Some(code),
        FailureLabel::Unrecorded(code) => Some(code.to_owned()),
    }
}

/// 失败日志的两个字段（阶段枚举名、原因枚举名或上游错误码）。
///
/// 与 [`report_cause`] 同源；没有记录原因时两个字段都为空——日志不写“不知道”，原因码那边
/// 才用固定分类码兜底。
pub(crate) fn labels(
    outcome: &SubmissionOutcome,
    errors: &[AgentError],
) -> (Option<String>, Option<String>) {
    match classify(outcome, errors) {
        Some(FailureLabel::Loop { phase, reason }) => (Some(phase), Some(reason)),
        Some(FailureLabel::Upstream(code)) => (None, Some(code)),
        Some(FailureLabel::Unrecorded(_)) | None => (None, None),
    }
}

/// 唯一的失败分类点：把一次提交的结局映射成稳定标签。
///
/// 成功与取消不是失败（返回 `None`）：日志与原因码都不该给它们编结论。
fn classify(outcome: &SubmissionOutcome, errors: &[AgentError]) -> Option<FailureLabel> {
    match outcome {
        SubmissionOutcome::Executed(report)
            if matches!(
                report.outcome,
                LoopOutcome::Failed | LoopOutcome::Interrupted
            ) =>
        {
            Some(loop_label(report.errors.first()))
        }
        SubmissionOutcome::Executed(_) => None,
        SubmissionOutcome::CancelledBeforeStart => None,
        SubmissionOutcome::NotProcessed(reason) => match reason {
            NotProcessedReason::Closing => None,
            NotProcessedReason::StartFailed => {
                Some(upstream_label(errors, "agent.runtime.start_failed"))
            }
            NotProcessedReason::Faulted => Some(upstream_label(errors, "agent.runtime.faulted")),
            NotProcessedReason::Failed { errors, .. } => Some(loop_label(errors.first())),
        },
    }
}

/// 循环失败的标签：阶段与原因取枚举名；没有错误记录时是“未记录”。
fn loop_label(error: Option<&LoopError>) -> FailureLabel {
    error.map_or(FailureLabel::Unrecorded("loop.failed"), |error| {
        FailureLabel::Loop {
            phase: format!("{:?}", error.phase),
            reason: format!("{:?}", error.reason),
        }
    })
}

/// 取报告顶层第一条上游错误码；没有错误记录时落到固定分类。
fn upstream_label(errors: &[AgentError], fallback: &'static str) -> FailureLabel {
    errors
        .first()
        .map_or(FailureLabel::Unrecorded(fallback), |error| {
            FailureLabel::Upstream(error.code().to_owned())
        })
}

#[cfg(test)]
#[path = "../../../tests/unit/subagent/execution/failure/tests.rs"]
mod tests;
