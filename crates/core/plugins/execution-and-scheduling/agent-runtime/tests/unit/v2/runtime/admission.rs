//! 准入阶段的配置合并规则：运行期旋钮非空即刷新，实例身份必须一致。

use super::*;
use agent_runtime_contracts::execution_and_scheduling::{AgentPresenter, ModelRef, ToolPolicy};

/// 一份带系统提示词的基线配置。
fn base() -> AgentOptions {
    let mut options = AgentOptions::new("agent".into(), "assistant");
    options.system_prompt = "keep me".into();
    options
}

/// UT for preserving the complete presenter snapshot through reused-instance admission.
/// # Brief
/// Unspecified fields survive; explicitly empty collections clear only their own field.
#[test]
fn ut_presenter_fields_merge_without_dropping_undeclared_configuration() {
    use agent_runtime_contracts::execution_and_scheduling::{
        AgentPresenter, AgentPresenterEffort, AgentPresenterMcpServer,
    };
    let mut current = base();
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
    assert_eq!(
        merge_options(&current, &base()).unwrap().presenter,
        current.presenter
    );
    let mut requested = base();
    requested.presenter.skills = Some(Vec::new());
    requested.presenter.max_turns = Some(2);
    let merged = merge_options(&current, &requested).unwrap();
    let mut expected = current.presenter;
    expected.skills = Some(Vec::new());
    expected.max_turns = Some(2);
    assert_eq!(merged.presenter, expected);
}

#[test]
fn a_model_is_taken_when_declared_and_kept_when_missing() {
    let current = base();
    let mut declared = base();
    declared.presenter.model = Some(ModelRef::new("provider-b", "model-b"));
    assert_eq!(
        merge_options(&current, &declared).unwrap().presenter.model,
        Some(ModelRef::new("provider-b", "model-b"))
    );
    let kept = merge_options(&current, &base()).unwrap();
    assert_eq!(
        kept.presenter.model, None,
        "an undeclared model must keep the current one instead of clearing it"
    );
}

#[test]
fn an_empty_string_keeps_the_current_value() {
    let current = base();
    let mut blank = base();
    blank.system_prompt = "   ".into();
    assert_eq!(
        merge_options(&current, &blank).unwrap().system_prompt,
        "keep me"
    );
    let mut declared = base();
    declared.system_prompt = "new instructions".into();
    assert_eq!(
        merge_options(&current, &declared).unwrap().system_prompt,
        "new instructions"
    );
}

#[test]
fn an_empty_extras_map_keeps_the_current_one() {
    let mut current = base();
    current
        .extras
        .insert("codeagent.team.name".into(), 1.into());
    assert_eq!(
        merge_options(&current, &base()).unwrap().extras,
        current.extras
    );
    let mut declared = base();
    declared
        .extras
        .insert("codeagent.team.name".into(), 2.into());
    assert_eq!(
        merge_options(&current, &declared).unwrap().extras,
        declared.extras
    );
}

#[test]
fn an_undeclared_tool_policy_keeps_the_narrowed_one() {
    let mut current = base();
    current.presenter.tool_policy = Some(ToolPolicy {
        allow: Some(vec!["bash".into()]),
        deny: Vec::new(),
        ..ToolPolicy::default()
    });
    assert_eq!(
        merge_options(&current, &base())
            .unwrap()
            .presenter
            .tool_policy,
        current.presenter.tool_policy
    );
    let mut declared = base();
    declared.presenter.tool_policy = Some(ToolPolicy {
        allow: None,
        deny: vec!["write".into()],
        ..ToolPolicy::default()
    });
    assert_eq!(
        merge_options(&current, &declared)
            .unwrap()
            .presenter
            .tool_policy,
        declared.presenter.tool_policy,
        "a declared policy is adopted as-is"
    );
}

#[test]
fn a_presenter_is_merged_field_by_field() {
    let mut current = base();
    current.presenter.initial_prompt = Some("/keep".into());
    let mut declared = base();
    declared.presenter.max_turns = Some(9);
    let merged = merge_options(&current, &declared).unwrap();
    assert_eq!(
        merged.presenter.max_turns,
        Some(9),
        "a declared field is adopted"
    );
    assert_eq!(
        merged.presenter.initial_prompt,
        Some("/keep".into()),
        "an undeclared field keeps the snapshot of the instance"
    );
    assert_eq!(
        merge_options(&base(), &base()).unwrap().presenter,
        AgentPresenter::default(),
        "two empty snapshots stay empty"
    );
}

#[test]
fn an_agent_kind_is_taken_when_declared_and_kept_when_missing() {
    let mut current = base();
    current.agent_kind = Some(AgentKind::Background);
    let kept = merge_options(&current, &base()).unwrap();
    assert_eq!(
        kept.agent_kind,
        Some(AgentKind::Background),
        "an undeclared kind must keep the dispatch form of the instance"
    );

    let mut declared = base();
    declared.agent_kind = Some(AgentKind::InheritFork);
    assert_eq!(
        merge_options(&current, &declared).unwrap().agent_kind,
        Some(AgentKind::InheritFork),
        "a declared kind is adopted"
    );
}

#[test]
fn a_different_agent_id_is_a_conflict() {
    let current = base();
    let mut other = base();
    other.agent_id = "someone-else".into();
    assert_eq!(
        merge_options(&current, &other).unwrap_err(),
        AgentError::AgentOptionsConflict
    );
}

#[test]
fn a_declared_parent_agent_id_must_match_but_none_is_kept() {
    let mut current = base();
    current.parent_agent_id = Some("parent".into());
    assert_eq!(
        merge_options(&current, &base()).unwrap().parent_agent_id,
        Some("parent".into()),
        "an undeclared parent keeps the current one"
    );
    let mut reparented = base();
    reparented.parent_agent_id = Some("other-parent".into());
    assert_eq!(
        merge_options(&current, &reparented).unwrap_err(),
        AgentError::AgentOptionsConflict
    );
    let mut undeclared = base();
    undeclared.parent_agent_id = None;
    let mut child = base();
    child.parent_agent_id = Some("parent".into());
    let adopted = merge_options(&base(), &child).unwrap();
    assert_eq!(
        adopted.parent_agent_id,
        Some("parent".into()),
        "an instance without a parent adopts the declared one"
    );
    assert_eq!(
        merge_options(&base(), &undeclared).unwrap().parent_agent_id,
        None
    );
}
