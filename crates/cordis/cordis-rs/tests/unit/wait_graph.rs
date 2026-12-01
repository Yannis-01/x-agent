use super::*;

fn edge(from: u64, to: u64, interruptible: bool) -> Link {
    Link {
        from: WaitNode::Callback(from),
        to: WaitNode::Callback(to),
        interrupt: interruptible.then(|| oneshot::channel().0),
    }
}

#[test]
fn adjacency_walk_finds_an_interruptible_edge_and_removal_breaks_the_cycle() {
    let mut graph = Graph::default();
    graph.insert(edge(1, 2, false));
    let cancellable = graph.insert(edge(2, 3, true));
    graph.insert(edge(100, 101, true));
    assert_eq!(
        graph
            .cycle(WaitNode::Callback(3), WaitNode::Callback(1))
            .unwrap()
            .interruptible_link,
        Some(cancellable)
    );
    graph.remove(cancellable).unwrap();
    assert!(
        graph
            .cycle(WaitNode::Callback(3), WaitNode::Callback(1))
            .is_none()
    );
    assert!(!graph.outgoing.contains_key(&WaitNode::Callback(2)));
    assert!(graph.outgoing.contains_key(&WaitNode::Callback(100)));
}

#[test]
fn removing_one_of_two_edges_between_the_same_nodes_preserves_the_other() {
    let mut graph = Graph::default();
    let first = graph.insert(edge(1, 2, true));
    let second = graph.insert(edge(1, 2, true));
    graph.remove(first).unwrap();
    assert_eq!(
        graph
            .cycle(WaitNode::Callback(2), WaitNode::Callback(1))
            .unwrap()
            .interruptible_link,
        Some(second)
    );
    graph.remove(second).unwrap();
    assert!(graph.links.is_empty());
    assert!(graph.outgoing.is_empty());
}

#[test]
fn direct_self_wait_is_a_cycle_even_when_the_node_has_no_outgoing_edges() {
    let graph = Graph::default();
    assert!(
        graph
            .cycle(WaitNode::Callback(1), WaitNode::Callback(1))
            .is_some()
    );
    assert!(
        graph
            .cycle(WaitNode::Callback(1), WaitNode::Callback(2))
            .is_none()
    );
}
