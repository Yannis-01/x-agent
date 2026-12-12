//! `execute_sync` 的纯逻辑：选项翻译（来源与创建模式标签）、会话权限模式映射与提交报告投影。
//!
//! 用例驱动私有的 `agent_options` / `permission_mode` 与 `project`，因此通过
//! `src/subagent/execute_sync.rs` 里的 `#[cfg(test)]` + `#[path]` 入口挂进 lib 测试目标；
//! 端到端的派发链路在 `tests/subagent_dispatch.rs`。

use agent_coordination_contracts::AgentCoordinationError;
use agent_coordination_contracts::subagent::{
    CallerContext, DispatchInput, DispatchResult, SubagentForm,
};
use agent_runtime_contracts::execution_and_scheduling::{
    AgentError, AgentKind, ErrorPhase, LoopError, LoopErrorReason, LoopOutcome, NotProcessedReason,
    RunReport, SubmissionId, SubmissionOutcome, SubmissionReport, UsageSummary,
};
use context_management_contracts::context::PermissionMode;
use core_contracts::{AgentId, SessionId};

use crate::subagent::types::DispatchPlan;

use super::{agent_options, permission_mode, project};

/// 一份最小的同步执行计划；投影只读 `agent_id`，其余字段保持可用即可。
fn plan() -> DispatchPlan {
    DispatchPlan {
        agent_id: AgentId::from("child"),
        caller: CallerContext {
            session_id: SessionId::from("parent"),
            agent_id: AgentId::from("lead"),
            agent_type: None,
        },
        parent_session_id: SessionId::from("parent"),
        parent_agent_id: Some(AgentId::from("lead")),
        depth: 1,
        form: SubagentForm::Sync,
        definition_name: "reviewer".to_owned(),
        system_prompt: "You review changes.".to_owned(),
        tool_policy: None,
        model: None,
        permission_mode: None,
        isolation: None,
        max_turns: None,
        cwd: None,
        input: DispatchInput::default(),
    }
}

/// 固定的用量：一次模型请求、两条工具调用。
fn usage() -> UsageSummary {
    UsageSummary {
        model_requests: 1,
        prompt_tokens: 10,
        completion_tokens: 5,
        tool_calls: 2,
    }
}

/// 把一条提交终态包成报告；报告顶层的 `errors` 是“输入没有开始执行”的原因。
fn report(outcome: SubmissionOutcome, errors: Vec<AgentError>) -> SubmissionReport {
    SubmissionReport {
        submission_id: SubmissionId::from("submission-0"),
        run_id: None,
        outcome,
        abort_requested: false,
        errors,
    }
}

/// 构造一条已执行的提交终态。
fn executed(
    outcome: LoopOutcome,
    reply: Option<&str>,
    errors: Vec<LoopError>,
) -> SubmissionOutcome {
    SubmissionOutcome::Executed(RunReport {
        run_id: Default::default(),
        outcome,
        reply: reply.map(str::to_owned),
        stop_reason: None,
        turn_count: 0,
        usage: usage(),
        // 投影不读首条消息标识；这里没有会话消息可对应。
        first_message_id: None,
        safe_exit: false,
        errors,
    })
}

/// 构造一条固定阶段与原因的 Loop 错误。
fn loop_error(message: &str) -> LoopError {
    LoopError {
        turn_id: None,
        phase: ErrorPhase::ModelRequest,
        reason: LoopErrorReason::HandlerFailed,
        message: message.to_owned(),
        retryable: false,
    }
}

/// `agent_options` 把执行形态写进 `agent_kind`，并只在后台与 fork 上关闭工具的后台能力。
#[test]
fn agent_options_carry_the_form_and_its_background_capability() {
    let mut plan = plan();
    for (form, expected) in [
        (SubagentForm::Sync, AgentKind::Sync),
        (SubagentForm::Background, AgentKind::Background),
        (SubagentForm::InheritFork, AgentKind::InheritFork),
    ] {
        plan.form = form;
        let options = agent_options(&plan);
        assert_eq!(options.agent_kind, Some(expected), "{form:?}");
        assert_eq!(
            options.source, "subagent",
            "the source stays the single subagent origin"
        );
        let allow_background = options
            .tool_policy
            .and_then(|policy| policy.allow_background);
        let expected_background = match form {
            SubagentForm::Sync => None,
            SubagentForm::Background | SubagentForm::InheritFork => Some(false),
        };
        assert_eq!(allow_background, expected_background, "{form:?}");
        assert_eq!(options.agent_id.as_str(), plan.agent_id.as_str());
        assert_eq!(options.agent_name, plan.definition_name);
    }
}

#[test]
fn permission_mode_names_map_to_the_session_contract() {
    let table = [
        ("default", PermissionMode::Default),
        ("plan", PermissionMode::Plan),
        ("accept_edits", PermissionMode::AcceptEdits),
        ("dont_ask", PermissionMode::DontAsk),
        ("bypass_permissions", PermissionMode::BypassPermissions),
        ("auto", PermissionMode::Auto),
    ];
    for (name, expected) in table {
        assert_eq!(permission_mode(Some(name)), Some(expected), "{name}");
    }

    // 未声明与不认识的名称都不猜：映射为 `None`，回退会话默认模式（由会话/宿主决定）。
    assert_eq!(permission_mode(None), None);
    assert_eq!(permission_mode(Some("not_a_mode")), None);
    assert_eq!(permission_mode(Some("")), None);
}

#[test]
fn an_executed_completed_report_becomes_a_sync_result() {
    let projected = project(
        &plan(),
        report(
            executed(LoopOutcome::Completed, Some("done"), Vec::new()),
            Vec::new(),
        ),
        42,
    )
    .expect("a completed run is a success");

    let DispatchResult::Sync(sync) = projected else {
        panic!("sync execution always projects the sync variant");
    };
    assert_eq!(sync.content.as_deref(), Some("done"));
    assert_eq!(sync.actual_form, SubagentForm::Sync);
    assert_eq!(sync.agent_id, AgentId::from("child"));
    assert_eq!(sync.tool_calls, 2);
    assert_eq!(sync.duration_ms, 42);
    assert_eq!(sync.usage, usage());
}

#[test]
fn a_stopped_report_is_a_success_and_an_empty_reply_has_no_content() {
    // `Stopped` 是成功终态：预算或主动停止之前交付的正文照样返回。
    let stopped = project(
        &plan(),
        report(
            executed(LoopOutcome::Stopped, Some("partial"), Vec::new()),
            Vec::new(),
        ),
        0,
    )
    .expect("a stopped run still returns what it produced");
    let DispatchResult::Sync(sync) = stopped else {
        panic!("sync execution always projects the sync variant");
    };
    assert_eq!(sync.content.as_deref(), Some("partial"));

    // 空白回复按“无输出”投影，而不是把空串塞给调用方。
    for reply in [None, Some(""), Some("   \n")] {
        let projected = project(
            &plan(),
            report(
                executed(LoopOutcome::Completed, reply, Vec::new()),
                Vec::new(),
            ),
            0,
        )
        .expect("a reply-less completion is still a success");
        let DispatchResult::Sync(sync) = projected else {
            panic!("sync execution always projects the sync variant");
        };
        assert_eq!(sync.content, None, "{reply:?} is treated as no output");
    }
}

#[test]
fn a_failed_report_carries_the_first_loop_error_in_the_detail() {
    let error = project(
        &plan(),
        report(
            executed(
                LoopOutcome::Failed,
                Some("ignored"),
                vec![
                    loop_error("the first failure"),
                    loop_error("the second failure"),
                ],
            ),
            Vec::new(),
        ),
        0,
    )
    .expect_err("a failed run is not a success");

    // 只取第一条 Loop 错误：它是阻止这次运行的直接原因，其余是连带记录。
    assert_eq!(
        error,
        AgentCoordinationError::Runtime {
            detail: "ModelRequest/HandlerFailed: the first failure".to_owned(),
        }
    );
    assert_eq!(error.code(), "runtime");
}

#[test]
fn an_interrupted_report_without_loop_errors_falls_back_to_the_outcome() {
    let error = project(
        &plan(),
        report(
            executed(LoopOutcome::Interrupted, None, Vec::new()),
            Vec::new(),
        ),
        0,
    )
    .expect_err("an interrupted run is not a success");
    assert_eq!(
        error,
        AgentCoordinationError::Runtime {
            detail: "Interrupted".to_owned(),
        }
    );
}

#[test]
fn a_cancelled_before_start_report_is_cancelled() {
    assert_eq!(
        project(
            &plan(),
            report(SubmissionOutcome::CancelledBeforeStart, Vec::new()),
            0,
        )
        .expect_err("a cancelled run is not a success"),
        AgentCoordinationError::Cancelled
    );
}

#[test]
fn a_closing_submission_is_cancelled_and_other_skips_keep_their_fallback() {
    assert_eq!(
        project(
            &plan(),
            report(
                SubmissionOutcome::NotProcessed(NotProcessedReason::Closing),
                Vec::new(),
            ),
            0,
        )
        .expect_err("a closing runtime is a cancellation, not a failure"),
        AgentCoordinationError::Cancelled
    );

    // 没有报告级错误时保留固定说明：不编造上游原因。
    assert_eq!(
        project(
            &plan(),
            report(
                SubmissionOutcome::NotProcessed(NotProcessedReason::StartFailed),
                Vec::new(),
            ),
            0,
        )
        .expect_err("a start failure is a runtime error"),
        AgentCoordinationError::Runtime {
            detail: "the run failed to start".to_owned(),
        }
    );
    assert_eq!(
        project(
            &plan(),
            report(
                SubmissionOutcome::NotProcessed(NotProcessedReason::Faulted),
                Vec::new(),
            ),
            0,
        )
        .expect_err("a faulted instance is a runtime error"),
        AgentCoordinationError::Runtime {
            detail: "the agent instance faulted".to_owned(),
        }
    );
    assert_eq!(
        project(
            &plan(),
            report(
                SubmissionOutcome::NotProcessed(NotProcessedReason::Failed {
                    run_id: Default::default(),
                    errors: vec![loop_error("the previous run failed")],
                }),
                Vec::new(),
            ),
            0,
        )
        .expect_err("a failed predecessor is a runtime error"),
        AgentCoordinationError::Runtime {
            detail: "ModelRequest/HandlerFailed: the previous run failed".to_owned(),
        }
    );
}

#[test]
fn a_skipped_submission_appends_the_first_upstream_error_code() {
    // 报告顶层错误是“输入没有开始执行”的原因；只追加稳定 `code()`，不带上游自由文本。
    assert_eq!(
        project(
            &plan(),
            report(
                SubmissionOutcome::NotProcessed(NotProcessedReason::StartFailed),
                vec![AgentError::LoopCreateFailed],
            ),
            0,
        )
        .expect_err("a start failure is a runtime error"),
        AgentCoordinationError::Runtime {
            detail: "the run failed to start: agent.runtime.loop_create_failed".to_owned(),
        }
    );
    assert_eq!(
        project(
            &plan(),
            report(
                SubmissionOutcome::NotProcessed(NotProcessedReason::Faulted),
                vec![AgentError::WorkerFaulted],
            ),
            0,
        )
        .expect_err("a faulted instance is a runtime error"),
        AgentCoordinationError::Runtime {
            detail: "the agent instance faulted: agent.runtime.worker_faulted".to_owned(),
        }
    );

    // 多条错误只取第一条：报告按发生顺序排列，第一条才是直接原因。
    assert_eq!(
        project(
            &plan(),
            report(
                SubmissionOutcome::NotProcessed(NotProcessedReason::StartFailed),
                vec![AgentError::SessionCreateFailed, AgentError::WorkerFaulted],
            ),
            0,
        )
        .expect_err("a start failure is a runtime error"),
        AgentCoordinationError::Runtime {
            detail: "the run failed to start: agent.runtime.session_create_failed".to_owned(),
        }
    );
}
