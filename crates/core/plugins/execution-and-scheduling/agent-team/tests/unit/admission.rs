//! 准入监听的身份判断口径：只认本层实例（团队成员），只比身份字段。
//!
//! 拆分备注（2026-12-16）：与 `subagent` 插件的 `tests/unit/admission.rs` 共用同一组断言
//! 形状（`identity_conflict` 的用例逐字段一致）——两侧各持一份 `identity_conflict`，用同一组
//! 断言钉住不漂移。

use super::*;
use agent_runtime_contracts::execution_and_scheduling::{AgentKind, AgentOptions, ModelRef};
use serde_json::json;

/// 一个团队成员的实例配置。
fn team_options() -> AgentOptions {
    let mut options = AgentOptions::new("explorer".into(), "explorer");
    options.agent_type = "teammate".into();
    options.source = crate::team::lifecycle::TEAM_SOURCE.into();
    options
        .extras
        .insert(crate::team::lifecycle::EXTRA_TEAM.into(), json!("refactor"));
    options
}

#[test]
fn a_host_shaped_instance_is_not_owned() {
    assert!(!owns(&AgentOptions::new("agent".into(), "main")));
}

#[test]
fn a_plain_prompt_is_not_owned_even_with_an_agent_name() {
    let mut options = AgentOptions::new("agent".into(), "main");
    options.agent_type = "build".into();
    assert!(!owns(&options));
}

#[test]
fn team_instances_are_owned_and_subagent_instances_are_not() {
    assert!(owns(&team_options()));
    // 拆分（2026-12-16）：子代理由 `subagent` 插件的准入监听守护；本层只认团队来源
    // （值与 `subagent` 侧 `execution::options::SOURCE` 常量一致，用字面量钉住两侧人群不相交）。
    let mut subagent = AgentOptions::new("worker".into(), "worker");
    subagent.source = "subagent".into();
    subagent.agent_kind = Some(AgentKind::Background);
    assert!(
        !owns(&subagent),
        "a dispatched subagent is guarded by the subagent plugin, not this one"
    );
}

#[test]
fn a_different_agent_kind_is_an_identity_conflict() {
    let mut current = team_options();
    current.agent_kind = Some(AgentKind::Background);
    let mut requested = current.clone();
    requested.agent_kind = Some(AgentKind::InheritFork);
    assert!(identity_conflict(&current, &requested));

    // 未声明形态也是身份的一部分：实例已经带形态时，请求不能把它抹掉。
    requested.agent_kind = None;
    assert!(identity_conflict(&current, &requested));
}

#[test]
fn a_different_identity_is_a_conflict() {
    let mut requested = team_options();
    requested.agent_name = "someone-else".into();
    assert!(identity_conflict(&team_options(), &requested));
    let mut reparented = team_options();
    reparented.parent_agent_id = Some("other-parent".into());
    assert!(identity_conflict(&team_options(), &reparented));
}

#[test]
fn a_different_model_is_not_an_identity_conflict() {
    let mut requested = team_options();
    requested.presenter.model = Some(ModelRef::new("provider", "model-b"));
    requested.system_prompt = "new instructions".into();
    assert!(
        !identity_conflict(&team_options(), &requested),
        "runtime knobs are refreshed by the default merge rule, not guarded here"
    );
}
