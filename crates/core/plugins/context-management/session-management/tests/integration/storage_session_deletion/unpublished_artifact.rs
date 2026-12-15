//! 未进入发布的产物只在调用账本和终态事实一致时允许删除。

use super::*;
use codeagent_plugin_session_management::storage::{
    ExternalInvocationIntent, ExternalInvocationKind,
};
use sha2::{Digest, Sha256};

fn close_unpublished(store: &SqliteStore, db: &Connection) {
    store
        .create_branch_checked("main", "s", None, None)
        .unwrap();
    store
        .create_turn("turn", "s", "main", "input", "p", "{}", "{}", "{}", AT)
        .unwrap();
    db.execute("UPDATE turns SET state='Running' WHERE turn_id='turn'", [])
        .unwrap();
    let approval = "approval-turn-aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    let invocation_id = format!("{:x}", Sha256::digest(approval));
    let request_digest = format!("{:x}", Sha256::digest(b"unpublished body"));
    let intent = ExternalInvocationIntent {
        invocation_id: &invocation_id,
        turn_id: "turn",
        session_id: "s",
        turn_state_version: 0,
        kind: ExternalInvocationKind::Tool,
        plugin_id: "codeagent.tool.artifact",
        plugin_version: "1",
        idempotency_key: approval,
        request_digest: &request_digest,
        budget_snapshot_json: "{}",
    };
    assert_eq!(
        store.record_external_invocation(intent).unwrap(),
        codeagent_plugin_session_management::storage::InvocationAdmission::Committed
    );
    store.record_unpublished_invocation(intent).unwrap();
    db.execute("UPDATE turns SET state='Failed' WHERE turn_id='turn'", [])
        .unwrap();
}

#[test]
fn terminal_unpublished_artifact_allows_deletion_without_cleanup_job() {
    let (_temp, store, db) = fixture();
    close_unpublished(&store, &db);
    store.prepare_session_deletion(request(), &TOKEN).unwrap();
    let receipt = store
        .confirm_session_deletion(request(), &TOKEN, ELIGIBLE)
        .unwrap();
    assert!(!receipt.replayed);
    assert!(
        store
            .confirm_session_deletion(request(), &TOKEN, ELIGIBLE)
            .unwrap()
            .replayed
    );
    let jobs: i64 = db
        .query_row("SELECT COUNT(*) FROM session_artifact_gc_jobs", [], |row| {
            row.get(0)
        })
        .unwrap();
    assert_eq!(jobs, 0);
}

#[test]
fn malformed_or_missing_terminal_evidence_blocks_deletion() {
    for mutation in [
        "DELETE FROM events WHERE event_type='InvocationNotPublished'",
        "UPDATE events SET event_id='foreign' WHERE event_type='InvocationNotPublished'",
        "UPDATE events SET session_id='sibling' WHERE event_type='InvocationNotPublished'",
        "UPDATE events SET turn_id=NULL WHERE event_type='InvocationNotPublished'",
        "UPDATE events SET event_version=2 WHERE event_type='InvocationNotPublished'",
        "UPDATE events SET payload_json='{' WHERE event_type='InvocationNotPublished'",
        "UPDATE events SET payload_digest='false' WHERE event_type='InvocationNotPublished'",
        "UPDATE invocations SET phase='Completed'",
        "UPDATE invocations SET side_effect_state='OutcomeUnknown'",
        "UPDATE invocations SET result_reference='artifact:opaque'",
        "UPDATE invocations SET completed_at=NULL",
        "INSERT INTO events(event_id, session_id, turn_id, sequence, event_type, event_version,
              payload_json, payload_digest, occurred_at)
         SELECT replace(event_id, 'InvocationNotPublished', 'InvocationReconciled'), session_id,
             turn_id, sequence + 1, 'InvocationReconciled', event_version, payload_json,
             payload_digest, occurred_at FROM events WHERE event_type='InvocationNotPublished'",
    ] {
        let (_temp, store, db) = fixture();
        close_unpublished(&store, &db);
        db.execute_batch(mutation).unwrap();
        assert!(
            matches!(
                store.prepare_session_deletion(request(), &TOKEN),
                Err(StorageError::Conflict(_))
            ),
            "{mutation}"
        );
    }
}

#[test]
fn matching_payload_digests_do_not_substitute_for_the_invocation_identity() {
    let (_temp, store, db) = fixture();
    close_unpublished(&store, &db);
    let payload: String = db
        .query_row(
            "SELECT json_set(payload_json, '$.invocation_id', 'another-invocation')
             FROM events WHERE event_type='InvocationNotPublished'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    db.execute(
        "UPDATE events SET payload_json=?1, payload_digest=?2
         WHERE event_type IN ('InvocationStarted', 'InvocationNotPublished')",
        rusqlite::params![payload, format!("{:x}", Sha256::digest(payload.as_bytes()))],
    )
    .unwrap();
    assert!(matches!(
        store.prepare_session_deletion(request(), &TOKEN),
        Err(StorageError::Conflict(_))
    ));
}

#[test]
fn confirm_rechecks_the_terminal_event_even_if_the_digest_projection_is_unchanged() {
    let (_temp, store, db) = fixture();
    close_unpublished(&store, &db);
    store.prepare_session_deletion(request(), &TOKEN).unwrap();
    db.execute(
        "UPDATE events SET event_version=2 WHERE event_type='InvocationNotPublished'",
        [],
    )
    .unwrap();
    assert!(
        store
            .confirm_session_deletion(request(), &TOKEN, ELIGIBLE)
            .is_err()
    );
    assert!(store.session_exists("s").unwrap());
}
