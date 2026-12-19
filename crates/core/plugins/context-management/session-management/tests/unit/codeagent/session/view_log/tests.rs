use super::*;
use crate::support::user_message;
use context_management_contracts::session::{MessageExt, MessageId};
use std::sync::Arc;

fn msg(id: &str) -> Message {
    let mut m = user_message(id, id);
    m.head_mut().uuid = id.to_owned();
    m
}

fn ids(log: &ViewLog) -> Vec<String> {
    log.materialize()
        .unwrap()
        .into_iter()
        .map(|m| m.head().id.0.clone())
        .collect()
}

fn ids_at(log: &ViewLog, revision: u64) -> Vec<String> {
    log.materialize_at(revision)
        .unwrap()
        .unwrap()
        .into_iter()
        .map(|m| m.head().id.0.clone())
        .collect()
}

fn test_log(dir: &std::path::Path, page_size: usize) -> ViewLog {
    let store = Arc::new(MessageStore::with_page_size(
        dir.join("swap"),
        1_000_000,
        page_size,
    ));
    ViewLog::with_store(store)
}

#[test]
fn apply_append_replace_insert_delete_rewind_matches_reference_view() {
    let dir = tempfile::tempdir().unwrap();
    let mut log = test_log(dir.path(), 4096);
    assert_eq!(
        log.apply(Op::Append(vec![msg("a"), msg("b"), msg("c")]))
            .unwrap(),
        1
    );
    assert_eq!(ids(&log), ["a", "b", "c"]);
    assert_eq!(ids_at(&log, 1), ["a", "b", "c"]);
    assert_eq!(
        log.apply(Op::Replace {
            start: 1,
            end: 1,
            with: vec![msg("x")]
        })
        .unwrap(),
        2
    );
    assert_eq!(ids(&log), ["a", "x", "c"]);
    assert_eq!(ids_at(&log, 1), ["a", "b", "c"]);
    assert_eq!(
        log.apply(Op::Insert {
            at: 0,
            messages: vec![msg("z")]
        })
        .unwrap(),
        3
    );
    assert_eq!(ids(&log), ["z", "a", "x", "c"]);
    assert_eq!(log.apply(Op::Delete { start: 1, end: 2 }).unwrap(), 4);
    assert_eq!(ids(&log), ["z", "c"]);
    assert_eq!(log.apply(Op::Rewind { keep: 1 }).unwrap(), 5);
    assert_eq!(ids(&log), ["z"]);
    assert_eq!(ids_at(&log, 0), Vec::<String>::new());
    assert_eq!(ids_at(&log, 2), ["a", "x", "c"]);
    assert_eq!(ids_at(&log, 4), ["z", "c"]);
    assert!(log.materialize_at(6).unwrap().is_none());
}

#[test]
fn position_last_position_and_persisted_bounds_use_slot_metadata() {
    let dir = tempfile::tempdir().unwrap();
    let mut log = test_log(dir.path(), 4096);
    let mut duplicate = msg("dup");
    duplicate.head_mut().uuid = "dup-uuid".into();
    let mut non_persist = msg("view-only");
    non_persist.head_mut().is_persist = false;
    non_persist.head_mut().meta.insert(
        ORIGINAL_UUID_META.to_owned(),
        serde_json::json!("orig-uuid"),
    );
    let mut last = msg("last");
    last.head_mut().uuid = "last-uuid".into();
    log.apply(Op::Append(vec![
        duplicate.clone(),
        non_persist,
        duplicate,
        last,
    ]))
    .unwrap();
    assert_eq!(log.position(&MessageId("dup".into())).unwrap(), Some(0));
    assert_eq!(
        log.last_position(&MessageId("dup".into())).unwrap(),
        Some(2)
    );
    assert_eq!(log.position(&MessageId("missing".into())).unwrap(), None);
    assert_eq!(
        log.persisted_bounds(0, 3).unwrap(),
        Some(("dup-uuid".to_owned(), "last-uuid".to_owned()))
    );
    assert_eq!(
        log.persisted_bounds(1, 1).unwrap(),
        Some(("orig-uuid".to_owned(), "orig-uuid".to_owned()))
    );
    assert_eq!(log.next_persisted(1).unwrap(), Some("orig-uuid".to_owned()));
}

#[test]
fn failed_apply_does_not_mutate_view_or_revision() {
    let dir = tempfile::tempdir().unwrap();
    let mut log = test_log(dir.path(), 4096);
    log.apply(Op::Append(vec![msg("a")])).unwrap();
    assert!(log.apply(Op::Delete { start: 0, end: 5 }).is_err());
    assert_eq!(log.revision(), 1);
    assert_eq!(ids(&log), ["a"]);
}

#[test]
fn dead_slots_pages_are_swapped_out_and_reloaded_for_history() {
    let dir = tempfile::tempdir().unwrap();
    let mut log = test_log(dir.path(), 64);
    let first = log.apply(Op::Append(vec![msg("a")])).unwrap();
    assert_eq!(first, 1);
    log.apply(Op::Replace {
        start: 0,
        end: 0,
        with: vec![msg("b")],
    })
    .unwrap();
    assert_eq!(ids(&log), ["b"]);
    assert_eq!(ids_at(&log, 1), ["a"]);
    assert_eq!(ids(&log), ["b"]);
}
