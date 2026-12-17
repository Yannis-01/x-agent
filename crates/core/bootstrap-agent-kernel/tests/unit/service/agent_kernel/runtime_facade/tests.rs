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
    assert!(
        stop_reason.is_none(),
        "must not fabricate a specific budget reason"
    );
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
    bad_model.agent_options.presenter.model =
        Some(agent_runtime_contracts::execution_and_scheduling::ModelRef::new("", "m"));
    assert_eq!(
        normalize_request(bad_model).unwrap_err(),
        AgentError::InvalidInput
    );
}

#[test]
fn normalize_trims_and_sorts_like_v2() {
    let mut req = request(" s ", " hello ");
    req.agent_options.agent_name = " main ".to_owned();
    req.agent_options.presenter.tool_policy = Some(
        agent_runtime_contracts::execution_and_scheduling::ToolPolicy {
            allow: Some(vec![
                " b ".to_owned(),
                "a".to_owned(),
                "b".to_owned(),
                " ".to_owned(),
            ]),
            deny: vec![" c ".to_owned(), "c".to_owned()],
            allow_background: None,
        },
    );
    let normalized = normalize_request(req).expect("valid request");
    assert_eq!(normalized.session_id.as_str(), "s");
    assert_eq!(normalized.agent_options.agent_name, "main");
    let policy = normalized
        .agent_options
        .presenter
        .tool_policy
        .expect("policy");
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
    let facade_only = AgentKernelStartup {
        enabled: false,
        facade: true,
    };
    assert!(!facade_only.facade_requested());
    // 并行装配单独开启仍是 PR-6 语义：v2 权威，不替代。
    let parallel_only = AgentKernelStartup {
        enabled: true,
        facade: false,
    };
    assert!(!parallel_only.facade_requested());
    let both = AgentKernelStartup {
        enabled: true,
        facade: true,
    };
    assert!(both.facade_requested());
}

/// 实例复用合并规则逐字段镜像 v2 admission::merge_options：身份必须一致，
/// 运行期旋钮非空即刷新、未声明沿用。
#[test]
fn merge_options_mirrors_v2_rules() {
    use agent_runtime_contracts::execution_and_scheduling::{AgentKind, ModelRef, ToolPolicy};
    let current = AgentOptions {
        agent_id: "agent-a".into(),
        parent_agent_id: Some("parent-a".into()),
        agent_name: "reviewer".to_owned(),
        agent_type: "reviewer".to_owned(),
        agent_kind: Some(AgentKind::Sync),
        system_prompt: "prompt".to_owned(),
        extras: [("k".to_owned(), serde_json::json!("v"))]
            .into_iter()
            .collect(),
        presenter: agent_runtime_contracts::execution_and_scheduling::AgentPresenter {
            tool_policy: Some(ToolPolicy::default()),
            model: Some(ModelRef::new("script", "script-model")),
            ..Default::default()
        },
        source: "subagent".to_owned(),
    };
    // agent_id 必须相等。
    let mut other = current.clone();
    other.agent_id = "agent-b".into();
    assert_eq!(
        merge_options(&current, &other).unwrap_err(),
        AgentError::AgentOptionsConflict
    );
    // parent：未声明沿用；双方声明必须相等；改归属冲突。
    let mut undeclared_parent = current.clone();
    undeclared_parent.parent_agent_id = None;
    assert_eq!(
        merge_options(&current, &undeclared_parent)
            .expect("keep")
            .parent_agent_id,
        Some("parent-a".into())
    );
    let mut changed_parent = current.clone();
    changed_parent.parent_agent_id = Some("parent-b".into());
    assert_eq!(
        merge_options(&current, &changed_parent).unwrap_err(),
        AgentError::AgentOptionsConflict
    );
    // 实例无父时声明即收养（v2 规则）。
    let mut orphan = current.clone();
    orphan.parent_agent_id = None;
    let adoption = merge_options(&orphan, &current).expect("adopt");
    assert_eq!(adoption.parent_agent_id, Some("parent-a".into()));
    // 未声明（空值）沿用当前值。
    let mut undeclared = current.clone();
    undeclared.agent_name = "  ".to_owned();
    undeclared.agent_type = String::new();
    undeclared.agent_kind = None;
    undeclared.system_prompt = String::new();
    undeclared.extras = Default::default();
    undeclared.presenter.tool_policy = None;
    undeclared.presenter.model = None;
    undeclared.source = String::new();
    assert_eq!(
        merge_options(&current, &undeclared).expect("keep all"),
        current
    );
    // 非空即刷新（运行期旋钮与可刷新字段）。
    let mut refreshed = current.clone();
    refreshed.presenter.model = Some(ModelRef::new("script", "other-model"));
    refreshed.system_prompt = "new prompt".to_owned();
    refreshed.presenter.tool_policy = Some(ToolPolicy {
        allow: Some(vec!["tool-a".to_owned()]),
        ..ToolPolicy::default()
    });
    let merged = merge_options(&current, &refreshed).expect("refresh");
    assert_eq!(merged.presenter.model, refreshed.presenter.model);
    assert_eq!(merged.system_prompt, "new prompt");
    assert_eq!(
        merged.presenter.tool_policy,
        refreshed.presenter.tool_policy
    );
}

/// 实例身份准入复用协同 admission 守护：本层装配的实例（team/subagent 来源或
/// 团队 extras 键）身份字段改写冲突；其它实例只走合并规则。
#[test]
fn admit_options_reuses_coordination_guard() {
    use agent_runtime_contracts::execution_and_scheduling::AgentKind;
    let mut member = AgentOptions::new("member-a".into(), "alice");
    member.source = "team".to_owned();
    member.extras = [("codeagent.team.name".to_owned(), serde_json::json!("alpha"))]
        .into_iter()
        .collect();
    // 团队成员：extras 冻结键改写冲突。
    let mut changed = member.clone();
    changed
        .extras
        .insert("codeagent.team.name".to_owned(), serde_json::json!("beta"));
    assert_eq!(
        admit_options(&member, &changed).unwrap_err(),
        AgentError::AgentOptionsConflict
    );
    // 同选项幂等通过。
    assert_eq!(admit_options(&member, &member).expect("identical"), member);
    // 子代理：形态是身份，改写冲突；model 是旋钮，刷新放行。
    let mut subagent = AgentOptions::new("child-a".into(), "reviewer");
    subagent.source = "subagent".to_owned();
    subagent.agent_kind = Some(AgentKind::Sync);
    let mut changed_kind = subagent.clone();
    changed_kind.agent_kind = Some(AgentKind::Background);
    assert_eq!(
        admit_options(&subagent, &changed_kind).unwrap_err(),
        AgentError::AgentOptionsConflict
    );
    let mut refreshed_model = subagent.clone();
    refreshed_model.presenter.model =
        Some(agent_runtime_contracts::execution_and_scheduling::ModelRef::new("script", "m"));
    assert!(admit_options(&subagent, &refreshed_model).is_ok());
    // 仅凭团队 extras 键也归本层守护（source 未声明）。
    let mut extras_only = AgentOptions::new("member-b".into(), "bob");
    extras_only.extras = [("codeagent.team.name".to_owned(), serde_json::json!("alpha"))]
        .into_iter()
        .collect();
    let mut renamed = extras_only.clone();
    renamed.agent_name = "bob-renamed".to_owned();
    assert_eq!(
        admit_options(&extras_only, &renamed).unwrap_err(),
        AgentError::AgentOptionsConflict
    );
    // 宿主装配的主会话（非本层来源）：名字刷新按合并规则放行。
    let main = AgentOptions::new("main-a".into(), "assistant");
    let mut renamed_main = main.clone();
    renamed_main.agent_name = "assistant-2".to_owned();
    let merged = admit_options(&main, &renamed_main).expect("main session refresh");
    assert_eq!(merged.agent_name, "assistant-2");
}

#[test]
fn loop_status_projection_covers_all_states() {
    assert_eq!(
        loop_status_for_state(RunState::Admitted),
        LoopStatus::Running
    );
    assert_eq!(
        loop_status_for_state(RunState::Running),
        LoopStatus::Running
    );
    assert_eq!(
        loop_status_for_state(RunState::WaitingExternal),
        LoopStatus::Running
    );
    assert_eq!(
        loop_status_for_state(RunState::Recovering),
        LoopStatus::Running
    );
    assert_eq!(
        loop_status_for_state(RunState::Reconciling),
        LoopStatus::Running
    );
    assert_eq!(
        loop_status_for_state(RunState::Suspended),
        LoopStatus::Running
    );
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
/// UT for preserving product presenter configuration outside the pure kernel.
/// # Brief
/// A reused facade keeps all undeclared fields and applies explicit empty collections.
#[test]
fn ut_presenter_merge_preserves_the_complete_snapshot() {
    use agent_runtime_contracts::execution_and_scheduling::{
        AgentPresenter, AgentPresenterEffort, AgentPresenterMcpServer, ModelRef, ToolPolicy,
    };
    let mut current = AgentOptions::new("presenter-agent".into(), "assistant");
    current.presenter = AgentPresenter {
        model: Some(ModelRef::new("provider", "model")),
        tool_policy: Some(ToolPolicy::default()),
        mcp_servers: Some(vec![AgentPresenterMcpServer::Named("tools".into())]),
        skills: Some(vec!["review".into()]),
        hooks: Some(Default::default()),
        effort: Some(AgentPresenterEffort::Name("high".into())),
        memory: Some("user".into()),
        permission_mode: Some("ask".into()),
        max_turns: Some(4),
        initial_prompt: Some("instructions".into()),
    };
    let mut requested = AgentOptions::new("presenter-agent".into(), "assistant");
    assert_eq!(
        merge_options(&current, &requested).unwrap().presenter,
        current.presenter
    );
    requested.presenter.skills = Some(Vec::new());
    requested.presenter.max_turns = Some(2);
    let merged = merge_options(&current, &requested).unwrap();
    let mut expected = current.presenter;
    expected.skills = Some(Vec::new());
    expected.max_turns = Some(2);
    assert_eq!(merged.presenter, expected);
}
