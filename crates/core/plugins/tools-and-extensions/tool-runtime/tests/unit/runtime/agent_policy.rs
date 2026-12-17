use super::AgentPolicyRegistry;
use agent_runtime_contracts::execution_and_scheduling::AgentId;
use agent_runtime_contracts::execution_and_scheduling::runtime::{
    AgentContext, AgentIdentity, AgentPresenter, ToolPolicy,
};
use core_contracts::SessionId;
use tool_execution_contracts::{ToolAuthority, ToolName};

fn identity(session: &str, instance: &str) -> AgentIdentity {
    AgentIdentity {
        runtime_id: "runtime".into(),
        session_id: SessionId::from(session),
        agent_instance_id: instance.into(),
        ..AgentIdentity::default()
    }
}

fn context(agent: &str, allow: Option<Vec<&str>>, deny: Vec<&str>) -> AgentContext {
    let mut presenter = AgentPresenter::default();
    presenter.tool_policy = Some(ToolPolicy {
        allow: allow.map(|names| names.into_iter().map(str::to_owned).collect()),
        deny: deny.into_iter().map(str::to_owned).collect(),
        allow_background: None,
    });
    AgentContext {
        identity: identity("session", agent),
        generation: 1,
        agent_id: AgentId::from(agent),
        parent_agent_id: None,
        agent_name: agent.to_owned(),
        agent_type: String::new(),
        mode: None,
        agent_kind: None,
        system_prompt: String::new(),
        extras: None,
        source: None,
        interactive: true,
        inheritance_tree: None,
        presenter,
    }
}

#[test]
fn registered_policy_resolves_by_session_and_instance() {
    let authority = ToolAuthority::new();
    let registry = AgentPolicyRegistry::new();
    let id = identity("session", "agent");
    registry
        .register(
            &id,
            &context("agent", Some(vec!["read_file"]), vec![]),
            &authority,
        )
        .unwrap();
    let policy = registry
        .resolve(&id.session_id, Some(id.agent_instance_id.as_str()))
        .unwrap();
    assert!(policy.permits_name(&ToolName::new("read_file").unwrap()));
    assert!(!policy.permits_name(&ToolName::new("write_file").unwrap()));
}

#[test]
fn deny_overrides_allow_and_unknown_instance_is_absent() {
    let authority = ToolAuthority::new();
    let registry = AgentPolicyRegistry::new();
    let id = identity("session", "agent");
    registry
        .register(&id, &context("agent", None, vec!["write_file"]), &authority)
        .unwrap();
    let policy = registry
        .resolve(&id.session_id, Some(id.agent_instance_id.as_str()))
        .unwrap();
    assert!(!policy.permits_name(&ToolName::new("write_file").unwrap()));
    assert!(policy.permits_name(&ToolName::new("read_file").unwrap()));
    assert!(
        registry
            .resolve(&id.session_id, Some("another-agent"))
            .is_none()
    );
    assert!(registry.resolve(&id.session_id, None).is_none());
}

#[test]
fn clear_removes_the_policy() {
    let authority = ToolAuthority::new();
    let registry = AgentPolicyRegistry::new();
    let id = identity("session", "agent");
    registry
        .register(&id, &context("agent", None, vec![]), &authority)
        .unwrap();
    registry.clear(&id).unwrap();
    assert!(
        registry
            .resolve(&id.session_id, Some(id.agent_instance_id.as_str()))
            .is_none()
    );
}
