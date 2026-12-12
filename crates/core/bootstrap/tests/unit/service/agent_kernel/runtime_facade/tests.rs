//! PR-9 facade 单元测试：错误/终态映射、输入规范化、opt-in 决策。

use super::*;
use crate::AgentKernelStartup;
use agent_runtime_contracts::execution_and_scheduling::{AgentOptions, LoopLimits, Prompt};
use core_contracts::agent_kernel::{KernelError, KernelErrorCode};

fn request(session: &str, text: &str) -> RunAgentRequest {
    RunAgentRequest::new(
        SessionId::new(session),
        Prompt::text(text),
        AgentOptions::new(session.into(), "main"),
    )
}

#[test]
fn kernel_error_mapping_keeps_v2_categories() {
    assert_eq!(
        map_kernel_error(KernelError::new(KernelErrorCode::InvalidInput, "x")),
        AgentError::InvalidInput
    );
    assert_eq!(
        map_kernel_error(KernelError::new(KernelErrorCode::RunNotFound, "x")),
        AgentError::NotFound
    );
    assert_eq!(
        map_kernel_error(KernelError::new(KernelErrorCode::IdempotencyConflict, "x")),
        AgentError::AgentOptionsConflict
    );
    assert_eq!(
        map_kernel_error(KernelError::new(KernelErrorCode::QueueFull, "x")),
        AgentError::QueueFull
    );
    assert_eq!(
        map_kernel_error(KernelError::new(KernelErrorCode::NotReady, "x")),
        AgentError::SessionUnavailable
    );
    assert_eq!(
        map_kernel_error(KernelError::new(KernelErrorCode::Internal, "x")),
        AgentError::WorkerFaulted
    );
}

#[test]
fn host_error_mapping_keeps_v2_categories() {
    assert_eq!(
        map_host_error(HostAdapterError::InvalidInput("x".to_owned())),
        AgentError::InvalidInput
    );
    assert_eq!(
        map_host_error(HostAdapterError::IdentityConflict("x".to_owned())),
        AgentError::AgentOptionsConflict
    );
    assert_eq!(
        map_host_error(HostAdapterError::Kernel(KernelError::new(
            KernelErrorCode::RunNotFound,
            "x"
        ))),
        AgentError::NotFound
    );
}

#[test]
fn terminal_projection_matches_dual_read_categories() {
    use crate::dual_read::{terminal_from_kernel, terminal_from_v2};
    for terminal in [
        RunTerminal::Completed,
        RunTerminal::Cancelled,
        RunTerminal::Failed,
    ] {
        let (outcome, stop_reason) = outcome_for_terminal(terminal);
        assert_eq!(
            terminal_from_v2(outcome, stop_reason.as_ref()),
            terminal_from_kernel(terminal),
            "facade report must round-trip the PR-7 terminal category for {terminal:?}"
        );
    }
    // BudgetExceeded → Stopped 且不伪造具体预算原因（内核终态不携带具体项）。
    // 归一类别差异（Stopped vs BudgetExceeded）是已登记的候选缺口，待裁决：
    // 内核补充预算终态明细后再对齐，不在适配层猜测 MaxTurns/MaxTokens。
    let (outcome, stop_reason) = outcome_for_terminal(RunTerminal::BudgetExceeded);
    assert_eq!(outcome, LoopOutcome::Stopped);
    assert!(stop_reason.is_none(), "must not fabricate a specific budget reason");
}

#[test]
fn normalize_rejects_invalid_inputs_like_v2() {
    assert_eq!(
        normalize_request(request("  ", "hello")).unwrap_err(),
        AgentError::InvalidInput
    );
    assert_eq!(
        normalize_request(request("s", "   ")).unwrap_err(),
        AgentError::InvalidInput
    );
    let mut empty_name = request("s", "hello");
    empty_name.agent_options.agent_name = "  ".to_owned();
    assert_eq!(
        normalize_request(empty_name).unwrap_err(),
        AgentError::InvalidInput
    );
    let mut self_parent = request("s", "hello");
    self_parent.agent_options.parent_agent_id = Some(self_parent.agent_options.agent_id.clone());
    assert_eq!(
        normalize_request(self_parent).unwrap_err(),
        AgentError::InvalidInput
    );
    let mut bad_model = request("s", "hello");
    bad_model.agent_options.model = Some(
        agent_runtime_contracts::execution_and_scheduling::ModelRef::new("", "m"),
    );
    assert_eq!(
        normalize_request(bad_model).unwrap_err(),
        AgentError::InvalidInput
    );
}

#[test]
fn normalize_trims_and_sorts_like_v2() {
    let mut req = request(" s ", " hello ");
    req.agent_options.agent_name = " main ".to_owned();
    req.agent_options.tool_policy = Some(
        agent_runtime_contracts::execution_and_scheduling::ToolPolicy {
            allow: Some(vec![" b ".to_owned(), "a".to_owned(), "b".to_owned(), " ".to_owned()]),
            deny: vec![" c ".to_owned(), "c".to_owned()],
            allow_background: None,
        },
    );
    let normalized = normalize_request(req).expect("valid request");
    assert_eq!(normalized.session_id.as_str(), "s");
    assert_eq!(normalized.agent_options.agent_name, "main");
    let policy = normalized.agent_options.tool_policy.expect("policy");
    assert_eq!(policy.allow, Some(vec!["a".to_owned(), "b".to_owned()]));
    assert_eq!(policy.deny, vec!["c".to_owned()]);
    // 正文不裁剪（与 v2 一致：只校验非空）。
    assert_eq!(normalized.prompt.text, " hello ");
    let _ = LoopLimits::default();
}

#[test]
fn opt_in_defaults_to_v2() {
    let startup = AgentKernelStartup::default();
    assert!(!startup.enabled);
    assert!(!startup.facade);
    assert!(!startup.facade_requested());
    // facade 单独开启不生效：必须同时开启并行装配。
    let facade_only = AgentKernelStartup { enabled: false, facade: true };
    assert!(!facade_only.facade_requested());
    // 并行装配单独开启仍是 PR-6 语义：v2 权威，不替代。
    let parallel_only = AgentKernelStartup { enabled: true, facade: false };
    assert!(!parallel_only.facade_requested());
    let both = AgentKernelStartup { enabled: true, facade: true };
    assert!(both.facade_requested());
}

#[test]
fn loop_status_projection_covers_all_states() {
    assert_eq!(loop_status_for_state(RunState::Admitted), LoopStatus::Running);
    assert_eq!(loop_status_for_state(RunState::Running), LoopStatus::Running);
    assert_eq!(loop_status_for_state(RunState::WaitingExternal), LoopStatus::Running);
    assert_eq!(loop_status_for_state(RunState::Recovering), LoopStatus::Running);
    assert_eq!(loop_status_for_state(RunState::Reconciling), LoopStatus::Running);
    assert_eq!(loop_status_for_state(RunState::Suspended), LoopStatus::Running);
    assert_eq!(
        loop_status_for_state(RunState::Terminated(RunTerminal::Completed)),
        LoopStatus::Completed
    );
    assert_eq!(
        loop_status_for_state(RunState::Terminated(RunTerminal::Cancelled)),
        LoopStatus::Stopped
    );
    assert_eq!(
        loop_status_for_state(RunState::Terminated(RunTerminal::Failed)),
        LoopStatus::Failed
    );
}
