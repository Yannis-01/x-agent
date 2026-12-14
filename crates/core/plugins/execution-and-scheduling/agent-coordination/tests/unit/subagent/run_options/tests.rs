//! `run_options` 的选项装配：来源、执行形态与工具的后台能力。
//!
//! 用例驱动私有的 `agent_options`，因此通过 `src/subagent/run_options.rs` 里的
//! `#[cfg(test)]` + `#[path]` 入口挂进 lib 测试目标；各形态的端到端链路在
//! `tests/subagent_dispatch.rs`，续命路径在 `tests/subagent_lifecycle.rs`。

use super::agent_options;
use agent_coordination_contracts::subagent::{CallerContext, DispatchInput, SubagentForm};
use agent_runtime_contracts::execution_and_scheduling::AgentKind;
use core_contracts::{AgentId, SessionId};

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

/// `agent_options` 把执行形态写进 `agent_kind`，并只在后台与 fork 上关闭工具的后台能力。
#[test]
fn agent_options_carry_the_form_and_its_background_capability() {
    let mut plan = plan();
    for (form, expected) in [
        (SubagentForm::Sync, AgentKind::Sync),
        (SubagentForm::Background, AgentKind::Background),
        (SubagentForm::InheritFork, AgentKind::InheritFork),
        // 运行时没有「静默」这一档：静默 fork 复用 fork 的形态。
        (SubagentForm::SilentFork, AgentKind::InheritFork),
    ] {
        plan.form = form;
        let options = agent_options(&plan);
        assert_eq!(options.agent_kind, Some(expected), "{form:?}");
        assert_eq!(
            options.source, "subagent",
            "the source stays the single subagent origin"
        );
        let allow_background = options
            .presenter
            .tool_policy
            .as_ref()
            .and_then(|policy| policy.allow_background);
        let expected_background = match form {
            SubagentForm::Sync => None,
            SubagentForm::Background | SubagentForm::InheritFork | SubagentForm::SilentFork => {
                Some(false)
            }
        };
        assert_eq!(allow_background, expected_background, "{form:?}");
        assert_eq!(options.agent_id.as_str(), plan.agent_id.as_str());
        assert_eq!(options.agent_name, plan.definition_name);
    }
}

/// 定义层给出的工具名单原样保留，后台能力只追加在它之上。
#[test]
fn the_definition_tool_policy_is_kept_besides_the_background_capability() {
    let mut plan = plan();
    plan.form = SubagentForm::Background;
    plan.tool_policy = Some(
        agent_runtime_contracts::execution_and_scheduling::ToolPolicy {
            allow: Some(vec!["read".to_owned()]),
            deny: vec!["write".to_owned()],
            ..Default::default()
        },
    );

    let options = agent_options(&plan);
    let policy = options
        .presenter
        .tool_policy
        .expect("the assembled policy exists");
    assert_eq!(policy.allow.as_deref(), Some(&["read".to_owned()][..]));
    assert_eq!(policy.deny, vec!["write".to_owned()]);
    assert_eq!(policy.allow_background, Some(false));
}
