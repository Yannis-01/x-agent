//! `run_options` 的选项装配：来源、执行形态与工具的后台能力。
//!
//! 用例驱动私有的 `agent_options`，因此通过 `src/subagent/run_options.rs` 里的
//! `#[cfg(test)]` + `#[path]` 入口挂进 lib 测试目标；各形态的端到端链路在
//! `tests/subagent_dispatch.rs`，续命路径在 `tests/subagent_lifecycle.rs`。

use super::agent_options;
use agent_runtime_contracts::execution_and_scheduling::AgentKind;
use agent_runtime_contracts::execution_and_scheduling::AgentPresenter;
use core_contracts::{AgentId, SessionId};
use subagent_contracts::subagent::{CallerContext, DispatchInput, SubagentForm};

use crate::subagent::types::DispatchPlan;

/// 一份最小的同步执行计划；装配只读身份、形态与工具策略。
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
        bubbles_asks: false,
        definition_name: "reviewer".to_owned(),
        system_prompt: "You review changes.".to_owned(),
        presenter: AgentPresenter {
            tool_policy: None,
            model: None,
            permission_mode: None,
            max_turns: None,

            ..AgentPresenter::default()
        },
        isolation: None,
        cwd: None,
        input: DispatchInput::default(),
    }
}

/// `agent_options` 把执行形态写进 `agent_kind`，配置快照由计划原样携带。
#[test]
fn agent_options_carry_the_form_and_the_plan_snapshot() {
    let mut plan = plan();
    plan.presenter.tool_policy = Some(
        agent_runtime_contracts::execution_and_scheduling::ToolPolicy {
            allow_background: None,
            ..Default::default()
        },
    );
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
        assert_eq!(
            options.presenter, plan.presenter,
            "the execution layer copies the plan snapshot verbatim"
        );
        assert_eq!(options.agent_id.as_str(), plan.agent_id.as_str());
        assert_eq!(options.agent_name, plan.definition_name);
    }
}

/// 调用方给的自定义扩展值原样透传到运行选项，派发层不解释也不增减。
#[test]
fn caller_extra_values_travel_into_the_run_options() {
    let mut plan = plan();
    let mut extra = agent_runtime_contracts::execution_and_scheduling::AgentExtras::new();
    extra.insert(
        "caller".to_owned(),
        serde_json::json!({ "workflow": "review" }),
    );
    extra.insert("silent".to_owned(), serde_json::json!(true));
    plan.input.extra = Some(extra.clone());

    let options = agent_options(&plan);
    assert_eq!(options.extras, extra);
    assert_eq!(
        options.extras["caller"]["workflow"],
        serde_json::json!("review")
    );
}

/// 没有扩展值（`extra` 为 `None` 或空映射）时运行选项里的映射为空：透传不影响既有装配。
#[test]
fn absent_extra_values_leave_the_run_extras_empty() {
    assert!(agent_options(&plan()).extras.is_empty());

    let mut empty = plan();
    empty.input.extra = Some(Default::default());
    assert!(agent_options(&empty).extras.is_empty());
}

/// 计划里的工具策略原样保留，派发层写回的后台能力位不再被覆盖。
#[test]
fn the_plan_tool_policy_is_kept_verbatim() {
    let mut plan = plan();
    plan.form = SubagentForm::Background;
    plan.presenter.tool_policy = Some(
        agent_runtime_contracts::execution_and_scheduling::ToolPolicy {
            allow: Some(vec!["read".to_owned()]),
            deny: vec!["write".to_owned()],
            allow_background: Some(false),
            ..Default::default()
        },
    );

    let options = agent_options(&plan);
    assert_eq!(options.presenter, plan.presenter);
    let policy = options
        .presenter
        .tool_policy
        .expect("the plan policy is kept");
    assert_eq!(policy.allow.as_deref(), Some(&["read".to_owned()][..]));
    assert_eq!(policy.deny, vec!["write".to_owned()]);
    assert_eq!(policy.allow_background, Some(false));
}
