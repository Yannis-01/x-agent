//! 回归检查跨主体引用、关联版本和无效回收计划不会改变原附件。

use super::*;

#[test]
fn negative_attachment_size_is_rejected_without_reserving_its_digest() {
    let store = SqliteStore::open_in_memory().unwrap();
    let path = format!("attachments/{DIGEST}");
    let register =
        |size| store.create_attachment("test", "owner", &path, DIGEST, size, "text/plain", CREATED);
    assert!(matches!(
        register(-1),
        Err(codeagent_plugin_session_management::storage::StorageError::Conflict(_))
    ));
    register(0).unwrap();
}

#[test]
fn attachment_reference_cannot_move_to_a_different_owner() {
    let (_directory, store, database) = fixture(&format!("attachments/{DIGEST}"));
    store
        .create_workspace(
            "other-workspace",
            "different-owner",
            "resources/storage",
            "p",
            CREATED,
        )
        .unwrap();
    store
        .create_session("other-session", "other-workspace", "p", CREATED, CREATED)
        .unwrap();

    assert!(
        store
            .add_attachment_reference("a", "other-session", None, None, "message", CREATED)
            .is_err()
    );
    assert_eq!(current_job(&database), "Pending");
    assert_eq!(reference_counts(&database), (0, 0));
}

#[test]
fn attachment_reference_turn_and_invocation_must_match_session() {
    let (_directory, store, database) = fixture(&format!("attachments/{DIGEST}"));
    store
        .create_session("second", "w", "p", CREATED, CREATED)
        .unwrap();
    create_turns(&store, "s", "s-main", &["local", "another-local"]);
    create_turns(&store, "second", "second-main", &["foreign"]);
    database.execute_batch(
        "INSERT INTO invocations(invocation_id, turn_id, kind, plugin_id, plugin_version,
                                 request_digest, phase, side_effect_state)
         VALUES ('from-other', 'foreign', 'Tool', 'test', '1', 'hash', 'Completed', 'None'),
                ('from-other-turn', 'another-local', 'Tool', 'test', '1', 'hash', 'Completed', 'None');",
    ).unwrap();
    for (turn, invocation) in [
        (Some("foreign"), None),
        (None, Some("from-other")),
        (Some("local"), Some("from-other-turn")),
    ] {
        assert!(
            store
                .add_attachment_reference("a", "s", turn, invocation, "message", CREATED)
                .is_err()
        );
    }
    assert_eq!(current_job(&database), "Pending");
    assert_eq!(reference_counts(&database), (0, 0));
    store
        .add_attachment_reference(
            "a",
            "s",
            Some("another-local"),
            Some("from-other-turn"),
            "message",
            CREATED,
        )
        .unwrap();
    assert_eq!(reference_counts(&database), (1, 1));
    assert_eq!(current_job(&database), "Cancelled");
}

#[test]
fn invalid_grace_deadline_cannot_orphan_an_attachment() {
    let (_directory, store, database) = fixture(&format!("attachments/{DIGEST}"));
    store
        .add_attachment_reference("a", "s", None, None, "message", CREATED)
        .unwrap();
    assert!(
        store
            .remove_attachment_reference("a", "s", "message", "invalid-clock")
            .is_err()
    );
    assert_eq!(current_job(&database), "Cancelled");
    assert_eq!(reference_counts(&database), (1, 1));
    store
        .remove_attachment_reference("a", "s", "message", ELIGIBLE)
        .unwrap();
    assert_eq!(current_job(&database), "Pending");
    assert_eq!(reference_counts(&database), (0, 0));
}

fn create_turns(store: &SqliteStore, session: &str, branch: &str, turns: &[&str]) {
    store
        .create_branch_checked(branch, session, None, None)
        .unwrap();
    for turn in turns {
        store
            .create_turn(
                turn, session, branch, "input", "config", "{}", "{}", "{}", CREATED,
            )
            .unwrap();
    }
}

fn reference_counts(database: &Connection) -> (i64, i64) {
    database
        .query_row(
            "SELECT ref_count, (SELECT COUNT(*) FROM attachment_references WHERE attachment_id='a')
         FROM attachments WHERE attachment_id='a'",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap()
}
