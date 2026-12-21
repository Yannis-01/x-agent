//! `failure` 的原因码与日志字段：只取稳定标识、按报告取值、绝不带上游自由文本。
//!
//! 用例驱动私有的 `classify` 投影（`report_cause` 与 `labels`），因此通过
//! `src/subagent/execution/failure.rs` 里的 `#[cfg(test)]` + `#[path]` 入口挂进 lib 测试目标；
//! 端到端的派发链路在 `tests/subagent_dispatch.rs` 与 `tests/tools.rs`。

use agent_runtime_contracts::execution_and_scheduling::{
    AgentError, ErrorPhase, LoopError, LoopErrorReason, LoopOutcome, NotProcessedReason, RunReport,
    SubmissionOutcome, UsageSummary,
};

use super::{labels, report_cause};

/// 构造一条固定阶段与原因的循环错误；`message` 用来验证自由文本不会进入原因码。
fn loop_error(message: &str) -> LoopError {
    LoopError {
        turn_id: None,
        phase: ErrorPhase::ModelRequest,
        reason: LoopErrorReason::HandlerFailed,
        message: message.to_owned(),
        retryable: false,
    }
}

/// 构造一条已执行终态。
fn executed(outcome: LoopOutcome, errors: Vec<LoopError>) -> SubmissionOutcome {
    SubmissionOutcome::Executed(RunReport {
        run_id: Default::default(),
        outcome,
        reply: None,
        stop_reason: None,
        turn_count: 0,
        usage: UsageSummary::default(),
        first_message_id: None,
        safe_exit: false,
        errors,
    })
}

#[test]
fn a_loop_failure_is_named_by_its_phase_and_reason() {
    let outcome = executed(
        LoopOutcome::Failed,
        vec![loop_error("the model request failed")],
    );
    assert_eq!(
        report_cause(&outcome, &[]),
        Some("loop.ModelRequest/HandlerFailed".to_owned())
    );
}

/// 上游消息可能带提示词或本机路径：原因码只能由枚举名组成。
#[test]
fn the_loop_message_never_reaches_the_cause() {
    let outcome = executed(
        LoopOutcome::Failed,
        vec![loop_error("the prompt was: super-secret")],
    );
    let cause = report_cause(&outcome, &[]).expect("a failed run has a cause");
    assert!(
        !cause.contains("secret"),
        "the cause never quotes the message: {cause}"
    );
}

/// 日志字段与原因码同源：同一份报告里，阶段/原因字段能反推出原因码，反之亦然。
#[test]
fn the_log_labels_and_the_cause_share_one_classification() {
    let outcome = executed(LoopOutcome::Failed, vec![loop_error("boom")]);
    let (phase, reason) = labels(&outcome, &[]);
    assert_eq!(phase.as_deref(), Some("ModelRequest"));
    assert_eq!(reason.as_deref(), Some("HandlerFailed"));
    assert_eq!(
        report_cause(&outcome, &[]),
        Some(format!(
            "loop.{}/{}",
            phase.expect("a loop failure has a phase"),
            reason.expect("a loop failure has a reason")
        ))
    );

    // 运行没有开始时，日志只有上游错误码一个字段；原因码就是那个码。
    let start_failed = SubmissionOutcome::NotProcessed(NotProcessedReason::StartFailed);
    let (phase, reason) = labels(&start_failed, &[AgentError::LoopCreateFailed]);
    assert_eq!(phase, None);
    assert_eq!(reason.as_deref(), Some("agent.runtime.loop_create_failed"));
    assert_eq!(
        report_cause(&start_failed, &[AgentError::LoopCreateFailed]),
        reason
    );

    // 失败但没有记录原因：日志留空，原因码用固定分类。
    let unrecorded = SubmissionOutcome::NotProcessed(NotProcessedReason::Faulted);
    assert_eq!(labels(&unrecorded, &[]), (None, None));
    assert_eq!(
        report_cause(&unrecorded, &[]),
        Some("agent.runtime.faulted".to_owned())
    );
}

/// 已执行但失败的运行取本次的第一条循环错误；成功与中断各按自己的结局。
#[test]
fn an_executed_run_reports_the_first_loop_label_only_when_it_failed() {
    let failed = executed(LoopOutcome::Failed, vec![loop_error("boom")]);
    assert_eq!(
        report_cause(&failed, &[]),
        Some("loop.ModelRequest/HandlerFailed".to_owned())
    );

    let interrupted = executed(LoopOutcome::Interrupted, vec![loop_error("stopped")]);
    assert_eq!(
        report_cause(&interrupted, &[]),
        Some("loop.ModelRequest/HandlerFailed".to_owned())
    );

    // 成功不是失败：旧分类不能跟着一次成功运行带出去。
    for outcome in [LoopOutcome::Completed, LoopOutcome::Stopped] {
        assert_eq!(report_cause(&executed(outcome, Vec::new()), &[]), None);
    }

    // 失败却没记录任何循环错误：给固定分类，而不是编一条消息。
    assert_eq!(
        report_cause(&executed(LoopOutcome::Failed, Vec::new()), &[]),
        Some("loop.failed".to_owned())
    );
}

/// 运行没有开始的两种原因取报告顶层的上游稳定码；没有错误记录时用固定分类。
#[test]
fn an_unstarted_run_reports_the_upstream_code_or_a_fixed_fallback() {
    let start_failed = SubmissionOutcome::NotProcessed(NotProcessedReason::StartFailed);
    assert_eq!(
        report_cause(&start_failed, &[AgentError::LoopCreateFailed]),
        Some("agent.runtime.loop_create_failed".to_owned())
    );
    assert_eq!(
        report_cause(&start_failed, &[]),
        Some("agent.runtime.start_failed".to_owned())
    );

    let faulted = SubmissionOutcome::NotProcessed(NotProcessedReason::Faulted);
    assert_eq!(
        report_cause(&faulted, &[AgentError::SessionCreateFailed]),
        Some("agent.runtime.session_create_failed".to_owned())
    );
    assert_eq!(
        report_cause(&faulted, &[]),
        Some("agent.runtime.faulted".to_owned())
    );
}

/// 前一运行失败导致本次输入未处理：原因在前一次运行的循环错误里。
#[test]
fn a_rejected_input_reports_the_previous_runs_loop_label() {
    let outcome = SubmissionOutcome::NotProcessed(NotProcessedReason::Failed {
        run_id: Default::default(),
        errors: vec![loop_error("the earlier run failed")],
    });
    assert_eq!(
        report_cause(&outcome, &[]),
        Some("loop.ModelRequest/HandlerFailed".to_owned())
    );
}

/// 取消与“运行时正在关闭”不是失败：不能给它们编一个失败原因。
#[test]
fn cancellation_and_closing_have_no_cause() {
    assert_eq!(
        report_cause(&SubmissionOutcome::CancelledBeforeStart, &[]),
        None
    );
    assert_eq!(
        report_cause(
            &SubmissionOutcome::NotProcessed(NotProcessedReason::Closing),
            &[]
        ),
        None
    );
}
