use super::*;
use crate::support;

fn ids(messages: &[Message]) -> Vec<&str> {
    messages.iter().map(|m| m.id.0.as_str()).collect()
}

fn uuids(messages: &[Message]) -> Vec<&str> {
    messages.iter().map(|m| m.uuid.as_str()).collect()
}

fn msg(id: &str) -> Message {
    support::user_message(id, id)
}

#[test]
fn append_advances_the_revision_and_materializes_the_view() {
    let mut log = MessageLog::new();
    assert_eq!(log.revision(), 0);
    assert_eq!(log.apply(Op::Append(vec![msg("a"), msg("b")])), 1);
    assert_eq!(log.revision(), 1);
    assert_eq!(ids(log.view()), ["a", "b"]);
    assert_eq!(log.position(&MessageId("b".into())), Some(1));
    assert_eq!(log.position(&MessageId("zz".into())), None);
}

#[test]
fn mid_view_edits_materialize_in_order() {
    let mut log = MessageLog::new();
    log.apply(Op::Append(vec![msg("a"), msg("b"), msg("c"), msg("d")]));
    log.apply(Op::Replace {
        start: 1,
        end: 2,
        with: vec![msg("x")],
        rewritten: Vec::new(),
    });
    assert_eq!(ids(log.view()), ["a", "x", "d"]);
    log.apply(Op::Insert {
        at: 0,
        messages: vec![msg("z")],
        rewritten: Vec::new(),
    });
    assert_eq!(ids(log.view()), ["z", "a", "x", "d"]);
    log.apply(Op::Insert {
        at: 4,
        messages: vec![msg("e")],
        rewritten: Vec::new(),
    });
    assert_eq!(ids(log.view()), ["z", "a", "x", "d", "e"]);
    log.apply(Op::Delete {
        start: 0,
        end: 1,
        rewritten: Vec::new(),
    });
    assert_eq!(ids(log.view()), ["x", "d", "e"]);
    log.apply(Op::Rewind { keep: 1 });
    assert_eq!(ids(log.view()), ["x"]);
    assert_eq!(log.revision(), 6);
}

#[test]
fn editing_ops_reassign_the_tail_uuids_and_replay_them() {
    let mut log = MessageLog::new();
    log.apply(Op::Append(vec![msg("a"), msg("b"), msg("c")]));
    // 替换 [a, b]：留在视图末尾的 c 换新 uuid，其余字段不变。
    log.apply(Op::Replace {
        start: 0,
        end: 1,
        with: vec![msg("x")],
        rewritten: vec!["c-2".into()],
    });
    assert_eq!(ids(log.view()), ["x", "c"]);
    assert_eq!(uuids(log.view()), ["", "c-2"]);
    // 在下标 1 之前插入：插入点之后的 c 再次重写。
    log.apply(Op::Insert {
        at: 1,
        messages: vec![msg("y")],
        rewritten: vec!["c-3".into()],
    });
    assert_eq!(uuids(log.view()), ["", "", "c-3"]);
    // 删除 [x, y]：后面没有消息，`rewritten` 为空。
    log.apply(Op::Delete {
        start: 0,
        end: 1,
        rewritten: Vec::new(),
    });
    assert_eq!(ids(log.view()), ["c"]);
    assert_eq!(uuids(log.view()), ["c-3"]);
    // 快照重放恢复各修订当时的 uuid。
    assert_eq!(uuids(&log.view_at(1).unwrap()), ["", "", ""]);
    assert_eq!(uuids(&log.view_at(2).unwrap()), ["", "c-2"]);
    assert_eq!(uuids(&log.view_at(3).unwrap()), ["", "", "c-3"]);
    assert_eq!(uuids(&log.view_at(4).unwrap()), ["c-3"]);
}

#[test]
fn view_at_returns_exact_snapshots_for_past_revisions() {
    let mut log = MessageLog::new();
    log.apply(Op::Append(vec![msg("a"), msg("b"), msg("c"), msg("d")]));
    log.apply(Op::Replace {
        start: 1,
        end: 2,
        with: vec![msg("x")],
        rewritten: Vec::new(),
    });
    log.apply(Op::Delete {
        start: 0,
        end: 0,
        rewritten: Vec::new(),
    });
    assert!(ids(&log.view_at(0).unwrap()).is_empty());
    assert_eq!(ids(&log.view_at(1).unwrap()), ["a", "b", "c", "d"]);
    assert_eq!(ids(&log.view_at(2).unwrap()), ["a", "x", "d"]);
    assert_eq!(ids(&log.view_at(3).unwrap()), ["x", "d"]);
    assert!(log.view_at(4).is_none());
}

#[test]
fn revision_ids_round_trip() {
    assert_eq!(revision_number(&revision_id(7)), Some(7));
    assert_eq!(
        revision_number(&MessageRevision {
            revision_id: "nope".into(),
        }),
        None
    );
}
