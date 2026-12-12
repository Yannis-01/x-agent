//! 子代理询问的根节点判定：只有当前节点不是根时才需要改路由。
use crate::inheritance_tree::subagent_root_agent_id;
use core_contracts::{AgentId, InheritanceTree};

/// 构造一个节点；子节点按声明顺序排列。
fn node(agent_id: &str, is_current: bool, children: Vec<InheritanceTree>) -> InheritanceTree {
    InheritanceTree {
        agent_id: AgentId::from(agent_id),
        children,
        is_current,
    }
}

/// SDV for a root agent's own ask.
/// # Brief
/// When the current node is the root, no rerouting happens: the caller keeps its own session.
#[test]
fn the_root_agent_keeps_its_own_route() {
    let tree = node("lead", true, vec![node("worker", false, Vec::new())]);
    assert_eq!(subagent_root_agent_id(&tree), None);
}

/// SDV for a nested agent's ask.
/// # Brief
/// A current node below the root returns the root agent identifier, including a grandchild.
#[test]
fn a_nested_agent_routes_to_the_root() {
    let tree = node(
        "lead",
        false,
        vec![node(
            "worker",
            false,
            vec![node("grandchild", true, Vec::new())],
        )],
    );
    assert_eq!(
        subagent_root_agent_id(&tree).map(AgentId::as_str),
        Some("lead")
    );
}

/// SDV for a tree without a current node.
/// # Brief
/// A malformed or legacy tree has no rerouting target; the original session route is kept.
#[test]
fn a_tree_without_a_current_node_keeps_the_original_route() {
    let tree = node("lead", false, vec![node("worker", false, Vec::new())]);
    assert_eq!(subagent_root_agent_id(&tree), None);
}
