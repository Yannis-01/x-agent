//! `project_outcome` 的口径：同一份上游报告只产出一个状态、摘要与分类。
//!
//! 这些用例直接驱动投影函数本身（不经运行时替身）：投影是后台收场与续命收场共用的唯一判断点，
//! 每一行都必须与 `src/subagent/outcome.rs` 模块文档的口径表一致。`#[path]` 入口见
//! `src/subagent/outcome.rs`。
//!
//! 报告体复用 `tests/support/fake_services.rs` 里的构造器：运行报告字段多，另起一份只会漂移。

// 与后台监控台账、恢复层的单元测试共用同一份替身文件：多个 `#[path]` 入口会让 clippy 把同一个
// 文件算作被加载多次。这是本仓测试基座的既有形态（辅助文件只能放在 `tests/support/`），因此只在
// 本入口放行这一条 lint。
#[allow(clippy::duplicate_mod)]
#[path = "../../../../support/fake_services.rs"]
#[allow(dead_code)]
mod fake_services;

use agent_coordination_contracts::subagent::SubagentStatus;
use agent_runtime_contracts::execution_and_scheduling::{
    LoopOutcome, NotProcessedReason, SubmissionOutcome,
};

use super::*;
use fake_services::{default_usage, run_report};

/// 已执行的报告：按终态与正文构造。
fn executed(outcome: LoopOutcome, reply: Option<&str>) -> SubmissionOutcome {
    SubmissionOutcome::Executed(run_report(outcome, reply, default_usage(), Vec::new()))
}

#[test]
fn a_completed_report_is_completed_and_keeps_the_reply() {
    let projection = project_outcome(&executed(LoopOutcome::Completed, Some("done")));

    assert_eq!(projection.status, SubagentStatus::Completed);
    assert_eq!(projection.summary.as_deref(), Some("done"));
    assert_eq!(
        projection.error_type, None,
        "a successful run must clear the previous classification"
    );
}

#[test]
fn a_stopped_report_counts_as_completed() {
    // 预算是主动停止：结果在停止之前已经交付，与同步执行的投影同口径。
    let projection = project_outcome(&executed(LoopOutcome::Stopped, Some("partial")));

    assert_eq!(projection.status, SubagentStatus::Completed);
    assert_eq!(projection.summary.as_deref(), Some("partial"));
}

#[test]
fn a_blank_reply_is_no_output() {
    let projection = project_outcome(&executed(LoopOutcome::Completed, Some("   ")));

    assert_eq!(projection.status, SubagentStatus::Completed);
    assert_eq!(projection.summary, None);
}

#[test]
fn a_failed_report_is_failed_and_classified() {
    let projection = project_outcome(&executed(LoopOutcome::Failed, Some("ignored")));

    assert_eq!(projection.status, SubagentStatus::Failed);
    assert_eq!(
        projection.summary, None,
        "a failed run does not deliver the partial reply as a summary"
    );
    assert_eq!(projection.error_type, Some(RUN_FAILED));
}

#[test]
fn an_interrupted_report_is_failed() {
    let projection = project_outcome(&executed(LoopOutcome::Interrupted, None));

    assert_eq!(projection.status, SubagentStatus::Failed);
    assert_eq!(projection.error_type, Some(RUN_FAILED));
}

#[test]
fn a_run_cancelled_before_start_is_terminated_not_failed() {
    // “没开始”不是“跑失败”：记成 Failed 会让展示、幂等判断与恢复候选一起说错话。
    let projection = project_outcome(&SubmissionOutcome::CancelledBeforeStart);

    assert_eq!(projection.status, SubagentStatus::Terminated);
    assert_eq!(projection.summary, None);
    assert_eq!(projection.error_type, Some(CANCELLED));
}

#[test]
fn a_closing_runtime_is_terminated() {
    let projection = project_outcome(&SubmissionOutcome::NotProcessed(
        NotProcessedReason::Closing,
    ));

    assert_eq!(projection.status, SubagentStatus::Terminated);
    assert_eq!(projection.error_type, Some(CLOSING));
}

#[test]
fn an_unstarted_input_is_failed_with_its_own_classification() {
    let projection = project_outcome(&SubmissionOutcome::NotProcessed(
        NotProcessedReason::StartFailed,
    ));

    assert_eq!(projection.status, SubagentStatus::Failed);
    assert_eq!(projection.error_type, Some(START_FAILED));
}

#[test]
fn a_faulted_instance_is_failed_with_its_own_classification() {
    let projection = project_outcome(&SubmissionOutcome::NotProcessed(
        NotProcessedReason::Faulted,
    ));

    assert_eq!(projection.status, SubagentStatus::Failed);
    assert_eq!(projection.error_type, Some(FAULTED));
}

#[test]
fn a_previous_failed_run_is_reported_as_a_failed_run() {
    let projection = project_outcome(&SubmissionOutcome::NotProcessed(
        NotProcessedReason::Failed {
            errors: Vec::new(),
            run_id: Default::default(),
        },
    ));

    assert_eq!(projection.status, SubagentStatus::Failed);
    assert_eq!(projection.error_type, Some(RUN_FAILED));
}
