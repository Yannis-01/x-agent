//! `InheritanceIndex` 的建树规则：自根向下、唯一当前节点、父缺失时当根。
//!
//! 索引只表达结构事实：它不参与准入判断，也不做持久化。这里覆盖建树的三种边界：
//! 完整三层链、父节点未登记、以及目标代理从未登记。

use super::*;

/// 树的层数：根节点算一层。
fn depth(tree: &InheritanceTree) -> usize {
    1 + tree.children.iter().map(depth).max().unwrap_or(0)
}

/// 收集整棵树里标记为当前节点的节点。
fn current_nodes(tree: &InheritanceTree) -> Vec<&InheritanceTree> {
    let mut current = Vec::new();
    if tree.is_current {
        current.push(tree);
    }
    for child in &tree.children {
        current.extend(current_nodes(child));
    }
    current
}

/// 按先序把整棵树里的代理标识收集到 `into`。
fn identifiers(tree: &InheritanceTree, into: &mut Vec<String>) {
    into.push(tree.agent_id.as_str().to_owned());
    for child in &tree.children {
        identifiers(child, into);
    }
}

/// 三层链 A→B→C：树根是 A，深度为 3，`is_current` 恰好一个且指向 C。
#[test]
fn a_three_level_chain_builds_from_the_root_with_one_current_node() {
    let mut index = InheritanceIndex::default();
    index.record("A".into(), None, "alpha");
    index.record("B".into(), Some("A".into()), "beta");
    index.record("C".into(), Some("B".into()), "gamma");

    let tree = index
        .tree_for(&AgentId::from("C"))
        .expect("a recorded agent has a tree");

    assert_eq!(
        tree.agent_id.as_str(),
        "A",
        "the root is the topmost parent"
    );
    assert_eq!(depth(&tree), 3, "A → B → C is three levels");
    assert!(!tree.is_current, "the root is not the current node");

    let [b] = tree.children.as_slice() else {
        panic!("the root has exactly one child: {tree:?}");
    };
    assert_eq!(b.agent_id.as_str(), "B");
    assert!(!b.is_current);
    let [c] = b.children.as_slice() else {
        panic!("B has exactly one child: {b:?}");
    };
    assert_eq!(c.agent_id.as_str(), "C");

    let current = current_nodes(&tree);
    assert_eq!(current.len(), 1, "exactly one node is current");
    assert_eq!(current[0].agent_id.as_str(), "C");
}

/// 只登记 C 且父 B 不存在：C 就是树根，且是唯一的当前节点。
#[test]
fn an_unknown_parent_makes_the_node_its_own_root() {
    let mut index = InheritanceIndex::default();
    index.record("C".into(), Some("B".into()), "gamma");

    let tree = index
        .tree_for(&AgentId::from("C"))
        .expect("a recorded agent has a tree");

    assert_eq!(tree.agent_id.as_str(), "C");
    assert!(tree.is_current);
    assert!(
        tree.children.is_empty(),
        "an unknown parent has no node to attach to"
    );
}

/// 从未登记的代理没有树：返回 `None`，不 panic。
#[test]
fn an_unrecorded_agent_has_no_tree() {
    let index = InheritanceIndex::default();

    assert_eq!(index.tree_for(&AgentId::from("ghost")), None);
}

/// 父链接成环时建树必须终止，且每个节点只出现一次。
#[test]
fn a_parent_cycle_terminates_without_duplicating_nodes() {
    let mut index = InheritanceIndex::default();
    index.record("A".into(), Some("B".into()), "alpha");
    index.record("B".into(), Some("A".into()), "beta");

    // 自 A 向上先到 B；再从 B 回到 A 时命中已访问集合，因此在 B 停下并自 B 向下展开。
    let tree = index.tree_for(&AgentId::from("A")).expect("recorded");

    assert_eq!(tree.agent_id.as_str(), "B");
    assert!(!tree.is_current);
    let [current] = tree.children.as_slice() else {
        panic!("the cycle yields exactly one child: {tree:?}");
    };
    assert_eq!(current.agent_id.as_str(), "A");
    assert!(current.is_current);
    assert!(
        current.children.is_empty(),
        "a visited node is not expanded twice"
    );

    let mut ids = Vec::new();
    identifiers(&tree, &mut ids);
    ids.sort();
    assert_eq!(ids, ["A", "B"], "each cycle member appears exactly once");
}

/// 显示名按代理登记，与树结构分开保存。
#[test]
fn display_names_are_recorded_per_agent() {
    let mut index = InheritanceIndex::default();
    index.record("A".into(), None, "alpha");

    assert_eq!(index.display_name(&AgentId::from("A")), Some("alpha"));
    assert_eq!(index.display_name(&AgentId::from("missing")), None);
}

/// 兄弟节点按标识排序，建树结果与哈希遍历顺序无关。
#[test]
fn children_are_built_in_identifier_order() {
    let mut index = InheritanceIndex::default();
    index.record("root".into(), None, "root");
    index.record("b".into(), Some("root".into()), "b");
    index.record("a".into(), Some("root".into()), "a");

    let tree = index.tree_for(&AgentId::from("a")).expect("recorded");
    let children = tree
        .children
        .iter()
        .map(|child| child.agent_id.as_str())
        .collect::<Vec<_>>();
    assert_eq!(children, ["a", "b"]);
}
