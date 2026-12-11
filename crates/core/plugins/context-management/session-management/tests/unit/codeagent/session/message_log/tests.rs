use super::*;
use crate::support;
use context_management_contracts::session::MessageExt;

fn ids(messages: &[Message]) -> Vec<&str> {
    messages.iter().map(|m| m.head().id.0.as_str()).collect()
}

fn uuids(messages: &[Message]) -> Vec<&str> {
    messages.iter().map(|m| m.head().uuid.as_str()).collect()
}

fn msg(id: &str) -> Message {
    let mut message = support::user_message(id, id);
    message.head_mut().uuid = id.to_owned();
    message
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
    });
    assert_eq!(ids(log.view()), ["a", "x", "d"]);
    log.apply(Op::Insert {
        at: 0,
        messages: vec![msg("z")],
    });
    assert_eq!(ids(log.view()), ["z", "a", "x", "d"]);
    log.apply(Op::Insert {
        at: 4,
        messages: vec![msg("e")],
    });
    assert_eq!(ids(log.view()), ["z", "a", "x", "d", "e"]);
    log.apply(Op::Delete { start: 0, end: 1 });
    assert_eq!(ids(log.view()), ["x", "d", "e"]);
    log.apply(Op::Rewind { keep: 1 });
    assert_eq!(ids(log.view()), ["x"]);
    assert_eq!(log.revision(), 6);
}

#[test]
fn editing_ops_keep_message_uuids_stable() {
    let mut log = MessageLog::new();
    log.apply(Op::Append(vec![msg("a"), msg("b"), msg("c")]));
    // v2：编辑只改顺序与成员，不再重写后缀 uuid。
    log.apply(Op::Replace {
        start: 0,
        end: 1,
        with: vec![msg("x")],
    });
    assert_eq!(ids(log.view()), ["x", "c"]);
    assert_eq!(uuids(log.view()), ["x", "c"]);
    log.apply(Op::Insert {
        at: 1,
        messages: vec![msg("y")],
    });
    assert_eq!(uuids(log.view()), ["x", "y", "c"]);
    log.apply(Op::Delete { start: 0, end: 1 });
    assert_eq!(ids(log.view()), ["c"]);
    assert_eq!(uuids(log.view()), ["c"]);
    // 快照重放恢复各修订当时的视图（uuid 不再变化）。
    assert_eq!(uuids(&log.view_at(1).unwrap()), ["a", "b", "c"]);
    assert_eq!(uuids(&log.view_at(2).unwrap()), ["x", "c"]);
    assert_eq!(uuids(&log.view_at(3).unwrap()), ["x", "y", "c"]);
    assert_eq!(uuids(&log.view_at(4).unwrap()), ["c"]);
}

#[test]
fn view_at_returns_exact_snapshots_for_past_revisions() {
    let mut log = MessageLog::new();
    log.apply(Op::Append(vec![msg("a"), msg("b"), msg("c"), msg("d")]));
    log.apply(Op::Replace {
        start: 1,
        end: 2,
        with: vec![msg("x")],
    });
    log.apply(Op::Delete { start: 0, end: 0 });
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
