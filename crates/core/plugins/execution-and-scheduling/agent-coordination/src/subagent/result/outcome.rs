//! 收场投影：把一次提交报告翻译成台账状态、摘要与稳定失败分类的**唯一**实现。
//!
//! 在途 activation 表与恢复层回答的是同一个问题：“这次运行收场了没有、为什么”。两处各写一份映射，
//! 就会在同一份上游报告上给出互相矛盾的状态——一次“开始之前被取消”的运行，一边记 `Failed`、
//! 另一边记 `Terminated`——而重启投影、恢复候选与幂等判断都建立在这个状态上。因此本模块是
//! 唯一的投影点：两个收场方都从这里取结论，不再各自 `match` 上游枚举。
//!
//! # 投影口径
//!
//! | 上游结果 | 台账状态 | 失败分类 |
//! |---|---|---|
//! | `Executed(Completed \| Stopped)` | `Completed` | 无（成功不许带着旧分类） |
//! | `Executed(Failed \| Interrupted)` | `Failed` | `run_failed` |
//! | `CancelledBeforeStart` | `Terminated` | `cancelled` |
//! | `NotProcessed(Closing)` | `Terminated` | `closing` |
//! | `NotProcessed(StartFailed)` | `Failed` | `start_failed` |
//! | `NotProcessed(Faulted)` | `Failed` | `faulted` |
//! | `NotProcessed(Failed { .. })` | `Failed` | `run_failed` |
//!
//! `Stopped` 与同步执行同口径地算完成：它是预算或主动停止之前正常交付的结果，不是执行失败。
//! 取消（`CancelledBeforeStart`、`Closing`）记 `Terminated` 而不是 `Failed`：运行没有被执行，
//! 把“没开始”记成“跑失败”会让展示、幂等判断与恢复候选一起说错话。
//!
//! # 分类不是上游错误码
//!
//! 这五个分类描述“这次运行为什么没跑完”，与设计 §3.1.6.5 的 C8 上游分类
//! （`rate_limit`/`api_error`/`no_response_requested`/`process_crashed`）分属两个来源：后者表示
//! “换个时间重跑可能就好了”，是恢复候选的入口；前者表示“这次运行已经用掉了一次机会”，**永远
//! 不构成恢复候选**（见 [`crate::subagent::recovery`] 的模块文档）。上游结构化分类落地后，加映射
//! 的地方只有本模块。

use agent_coordination_contracts::subagent::SubagentStatus;
use agent_runtime_contracts::execution_and_scheduling::{
    LoopOutcome, NotProcessedReason, SubmissionOutcome,
};

/// 稳定失败分类：运行在开始之前被取消（`CancelledBeforeStart`）。
pub(crate) const CANCELLED: &str = "cancelled";

/// 稳定失败分类：运行时正在关闭，输入没有被处理（`NotProcessed(Closing)`）。
pub(crate) const CLOSING: &str = "closing";

/// 稳定失败分类：运行没有开始（`NotProcessed(StartFailed)`）。
pub(crate) const START_FAILED: &str = "start_failed";

/// 稳定失败分类：代理实例故障，输入没有被处理（`NotProcessed(Faulted)`）。
pub(crate) const FAULTED: &str = "faulted";

/// 稳定失败分类：执行了但没跑成，或前一 Run 失败导致本次输入未被处理。
pub(crate) const RUN_FAILED: &str = "run_failed";

/// 一次运行的收场投影：台账状态、摘要与稳定失败分类。
///
/// 三个字段同源同刻，调用方不得只取其中一部分再自己拼另一半——拼接出来的组合正是本模块要消除
/// 的第二个事实源。
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct OutcomeProjection {
    /// 写进派发台账的状态；只会是 `Completed`、`Failed` 或 `Terminated`。
    pub status: SubagentStatus,
    /// 结果摘要；只有成功的运行带正文，其余为 `None`。
    pub summary: Option<String>,
    /// 稳定失败分类；成功为 `None`（写入时据此清掉上一次运行的旧分类）。
    pub error_type: Option<&'static str>,
}

/// 把一次提交报告投影成收场结论；口径见模块文档。
pub(crate) fn project_outcome(outcome: &SubmissionOutcome) -> OutcomeProjection {
    match outcome {
        SubmissionOutcome::Executed(report) => match report.outcome {
            LoopOutcome::Completed | LoopOutcome::Stopped => OutcomeProjection {
                status: SubagentStatus::Completed,
                summary: non_empty(report.reply.as_deref()),
                error_type: None,
            },
            LoopOutcome::Failed | LoopOutcome::Interrupted => OutcomeProjection {
                status: SubagentStatus::Failed,
                summary: None,
                error_type: Some(RUN_FAILED),
            },
        },
        SubmissionOutcome::CancelledBeforeStart => OutcomeProjection {
            status: SubagentStatus::Terminated,
            summary: None,
            error_type: Some(CANCELLED),
        },
        SubmissionOutcome::NotProcessed(reason) => match reason {
            NotProcessedReason::Closing => OutcomeProjection {
                status: SubagentStatus::Terminated,
                summary: None,
                error_type: Some(CLOSING),
            },
            NotProcessedReason::StartFailed => OutcomeProjection {
                status: SubagentStatus::Failed,
                summary: None,
                error_type: Some(START_FAILED),
            },
            NotProcessedReason::Faulted => OutcomeProjection {
                status: SubagentStatus::Failed,
                summary: None,
                error_type: Some(FAULTED),
            },
            // 前一 Run 失败导致本次输入没有被处理：与“执行了但没跑成”是同一类结论。
            NotProcessedReason::Failed { .. } => OutcomeProjection {
                status: SubagentStatus::Failed,
                summary: None,
                error_type: Some(RUN_FAILED),
            },
        },
    }
}

/// 空白回复按“无输出”处理：调用方无法区分的空串不如直接给 `None`。
fn non_empty(reply: Option<&str>) -> Option<String> {
    reply
        .filter(|text| !text.trim().is_empty())
        .map(str::to_owned)
}

#[cfg(test)]
#[path = "../../../tests/unit/subagent/result/outcome/tests.rs"]
mod tests;
