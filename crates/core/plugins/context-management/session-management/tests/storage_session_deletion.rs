//! Session 删除确认、业务正文和附件队列事务的回归。

use codeagent_plugin_session_management::storage::{SessionDeletion, SqliteStore, StorageError};
use rusqlite::Connection;

const AT: &str = "2026-01-01T00:00:00Z";
const ELIGIBLE: &str = "2027-01-01T00:00:00Z";
const TOKEN: [u8; 32] = [7; 32];

fn request() -> SessionDeletion<'static> {
    SessionDeletion {
        session_id: "s",
        owner_id: "owner",
        expected_version: 0,
        request_id: "delete-request",
        idempotency_key: "delete-command",
    }
}

fn fixture() -> (tempfile::TempDir, SqliteStore, Connection) {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("delete.sqlite");
    let store = SqliteStore::open(&path).unwrap();
    store
        .create_workspace("w", "owner", "resources/storage", "p", AT)
        .unwrap();
    for id in ["s", "sibling"] {
        store.create_session(id, "w", "p", AT, AT).unwrap();
    }
    let observer = Connection::open(path).unwrap();
    (temp, store, observer)
}

#[test]
fn permanent_deletion_purges_all_branches_and_queues_only_unshared_attachments() {
    let (_temp, store, db) = fixture();
    store
        .create_branch_checked("main", "s", None, None)
        .unwrap();
    store
        .create_branch("fork", "s", Some("main"), "genesis", "p", "{}", AT)
        .unwrap();
    for (branch, turn) in [("main", "main-turn"), ("fork", "fork-turn")] {
        store
            .create_turn(turn, "s", branch, "input", "p", "{}", "{}", "{}", AT)
            .unwrap();
        store
            .create_message(
                turn,
                "s",
                branch,
                Some(turn),
                "user",
                Some("unique body"),
                "digest",
                AT,
            )
            .unwrap();
    }
    db.execute(
        "UPDATE turns SET state='Completed' WHERE session_id='s'",
        [],
    )
    .unwrap();
    store
        .insert_memory_document(
            "m",
            "owner",
            "w",
            Some("s"),
            "message",
            "rareterm",
            "hash",
            "1",
            AT,
        )
        .unwrap();
    store
        .insert_memory_document(
            "other",
            "owner",
            "w",
            Some("sibling"),
            "message",
            "rareterm",
            "hash",
            "1",
            AT,
        )
        .unwrap();
    for (id, byte, turn) in [("shared", 'a', "main-turn"), ("sole", 'b', "fork-turn")] {
        let digest = byte.to_string().repeat(64);
        store
            .create_attachment(
                id,
                "owner",
                &format!("attachments/{digest}"),
                &digest,
                1,
                "text/plain",
                AT,
            )
            .unwrap();
        store
            .add_attachment_reference(id, "s", Some(turn), None, "message", AT)
            .unwrap();
    }
    store
        .add_attachment_reference("shared", "sibling", None, None, "message", AT)
        .unwrap();

    store.prepare_session_deletion(request(), &TOKEN).unwrap();
    assert!(
        store
            .confirm_session_deletion(request(), &[1; 32], ELIGIBLE)
            .is_err()
    );
    let deletion = store
        .confirm_session_deletion(request(), &TOKEN, ELIGIBLE)
        .unwrap();
    assert!(!deletion.replayed);
    assert_eq!(deletion.state_version, 1);
    let replay = store
        .confirm_session_deletion(request(), &TOKEN, ELIGIBLE)
        .unwrap();
    assert!(replay.replayed);
    assert_eq!(replay.state_version, 1);
    assert!(store.create_session("s", "w", "p", AT, AT).is_err());

    let counts: (i64, i64, i64, i64, i64, i64) = db.query_row(
        "SELECT (SELECT COUNT(*) FROM sessions),
                (SELECT COUNT(*) FROM session_branches),
                (SELECT COUNT(*) FROM messages),
                (SELECT COUNT(*) FROM attachment_references),
                (SELECT COUNT(*) FROM attachment_gc_jobs WHERE attachment_id='sole' AND state='Pending'),
                (SELECT COUNT(*) FROM audit_records WHERE action='session.delete')",
        [],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)),
    ).unwrap();
    assert_eq!(counts, (1, 0, 0, 1, 1, 1));
    let hits = store.search_memory("owner", "rareterm", 5).unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].document_id, "other");
}

#[test]
fn preview_requires_exact_owner_version_and_quiescence() {
    let (_temp, store, db) = fixture();
    assert!(matches!(
        store.prepare_session_deletion(
            SessionDeletion {
                owner_id: "wrong",
                ..request()
            },
            &TOKEN
        ),
        Err(StorageError::NotFound(_))
    ));
    assert!(
        store
            .prepare_session_deletion(
                SessionDeletion {
                    expected_version: 1,
                    ..request()
                },
                &TOKEN
            )
            .is_err()
    );
    store.prepare_session_deletion(request(), &TOKEN).unwrap();

    store
        .create_branch_checked("main", "s", None, None)
        .unwrap();
    store
        .create_turn("latest", "s", "main", "input", "p", "{}", "{}", "{}", AT)
        .unwrap();
    assert!(
        store
            .confirm_session_deletion(request(), &TOKEN, ELIGIBLE)
            .is_err()
    );
    db.execute(
        "UPDATE turns SET state='Completed' WHERE turn_id='latest'",
        [],
    )
    .unwrap();
    assert!(
        store
            .confirm_session_deletion(request(), &TOKEN, ELIGIBLE)
            .is_err()
    );
    let refreshed = [9; 32];
    store
        .prepare_session_deletion(request(), &refreshed)
        .unwrap();
    assert!(
        store
            .confirm_session_deletion(request(), &TOKEN, ELIGIBLE)
            .is_err()
    );
    store
        .confirm_session_deletion(request(), &refreshed, ELIGIBLE)
        .unwrap();
}

#[test]
fn a_failed_commit_preserves_confirmation_until_expiry() {
    let (_temp, store, db) = fixture();
    store.prepare_session_deletion(request(), &TOKEN).unwrap();
    db.execute_batch(
        "CREATE TRIGGER block_delete BEFORE DELETE ON sessions
        BEGIN SELECT RAISE(ABORT, 'test rollback'); END;",
    )
    .unwrap();
    assert!(
        store
            .confirm_session_deletion(request(), &TOKEN, ELIGIBLE)
            .is_err()
    );
    db.execute_batch("DROP TRIGGER block_delete;").unwrap();
    db.execute("UPDATE session_delete_challenges SET expires_at=0", [])
        .unwrap();
    assert!(
        store
            .confirm_session_deletion(request(), &TOKEN, ELIGIBLE)
            .is_err()
    );
    let new_token = [8; 32];
    store
        .prepare_session_deletion(request(), &new_token)
        .unwrap();
    store
        .confirm_session_deletion(request(), &new_token, ELIGIBLE)
        .unwrap();
}

#[test]
fn a_legacy_cross_owner_reference_blocks_a_deletion_preview() {
    let (_temp, store, db) = fixture();
    let digest = "c".repeat(64);
    store
        .create_attachment(
            "a",
            "other-owner",
            &format!("attachments/{digest}"),
            &digest,
            1,
            "text/plain",
            AT,
        )
        .unwrap();
    db.execute_batch(
        "INSERT INTO attachment_references(attachment_id, session_id, reference_kind, created_at)
         VALUES ('a', 's', 'legacy', '2026-01-01T00:00:00Z');
         UPDATE attachments SET ref_count=1 WHERE attachment_id='a';",
    )
    .unwrap();
    assert!(store.prepare_session_deletion(request(), &TOKEN).is_err());
    let (refs, jobs): (i64, i64) = db
        .query_row(
            "SELECT (SELECT ref_count FROM attachments WHERE attachment_id='a'),
                (SELECT COUNT(*) FROM attachment_gc_jobs)",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!((refs, jobs), (1, 0));
}

#[test]
fn opaque_tool_results_cannot_be_silently_orphaned() {
    let (_temp, store, db) = fixture();
    store
        .create_branch_checked("main", "s", None, None)
        .unwrap();
    store
        .create_turn("turn", "s", "main", "input", "p", "{}", "{}", "{}", AT)
        .unwrap();
    db.execute_batch(
        "UPDATE turns SET state='Completed' WHERE turn_id='turn';
         INSERT INTO invocations(invocation_id, turn_id, kind, plugin_id, plugin_version,
             request_digest, phase, side_effect_state, result_reference)
         VALUES ('opaque', 'turn', 'Tool', 'codeagent.tool.artifact', '1',
             'digest', 'Completed', 'Completed', 'artifact:separate-file');",
    )
    .unwrap();
    assert!(store.prepare_session_deletion(request(), &TOKEN).is_err());
    let rows: i64 = db
        .query_row("SELECT COUNT(*) FROM invocations", [], |row| row.get(0))
        .unwrap();
    assert_eq!(rows, 1);
}

#[path = "storage_session_deletion/unpublished_artifact.rs"]
mod unpublished_artifact;

#[test]
fn verified_settled_artifacts_survive_logical_deletion_as_cleanup_jobs() {
    let (_temp, store, db) = fixture();
    let (id, digest) = create_settled_artifact(&store, &db, "codeagent.tool.artifact", "Tool");

    let proofs = store.session_deletion_artifacts(request()).unwrap();
    assert_eq!(proofs.len(), 1);
    assert!(store.prepare_session_deletion(request(), &TOKEN).is_err());
    store
        .prepare_session_deletion_with_artifacts(request(), &TOKEN, &proofs)
        .unwrap();
    assert!(
        store
            .confirm_session_deletion(request(), &TOKEN, ELIGIBLE)
            .is_err()
    );
    store
        .confirm_session_deletion_with_artifacts(request(), &TOKEN, ELIGIBLE, &proofs)
        .unwrap();
    assert!(!store.session_exists("s").unwrap());
    assert_eq!(
        db.query_row(
            "SELECT artifact_id, content_digest FROM session_artifact_gc_jobs",
            [],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
        )
        .unwrap(),
        (id, digest)
    );
    let retry_at = "2027-01-02T00:00:00Z";
    db.execute_batch("CREATE TRIGGER fail_cleanup_audit BEFORE INSERT ON audit_records
        WHEN NEW.action='session.artifact_gc' BEGIN SELECT RAISE(ABORT, 'test lease recovery'); END;").unwrap();
    let removed = codeagent_plugin_session_management::storage::AttachmentCleanupOutcome::Removed;
    assert!(
        store
            .sweep_session_artifact_gc(ELIGIBLE, retry_at, || false, |_, _| removed)
            .is_err()
    );
    db.execute_batch("DROP TRIGGER fail_cleanup_audit;")
        .unwrap();
    store.recover_session_artifact_gc().unwrap();
    let recovered = store
        .sweep_session_artifact_gc(ELIGIBLE, retry_at, || false, |_, _| removed)
        .unwrap();
    assert_eq!(recovered.removed, 1);
    let repeats = store
        .sweep_session_artifact_gc(
            ELIGIBLE,
            retry_at,
            || false,
            |_, _| panic!("already removed"),
        )
        .unwrap();
    assert_eq!(repeats.removed, 0);
}

fn create_settled_artifact(
    store: &SqliteStore,
    db: &Connection,
    plugin_id: &str,
    kind: &str,
) -> (String, String) {
    use sha2::{Digest, Sha256};
    store
        .create_branch_checked("main", "s", None, None)
        .unwrap();
    store
        .create_turn("turn", "s", "main", "input", "p", "{}", "{}", "{}", AT)
        .unwrap();
    db.execute(
        "UPDATE turns SET state='Completed' WHERE turn_id='turn'",
        [],
    )
    .unwrap();
    let approval = "approval-turn-aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    let id = format!("{:x}", Sha256::digest(approval.as_bytes()));
    let digest = format!("{:x}", Sha256::digest(b"approved fixture"));
    db.execute(
        "INSERT INTO approval_requests(approval_id, subject_id, session_id, turn_id, plugin_id,
            parameter_digest, risk_level, policy_version, state, decision, expires_at, created_at)
         VALUES (?1,'owner','s','turn',?4,?2,'high','test','Approved','approved',?3,?3)",
        rusqlite::params![approval, digest, AT, plugin_id],
    )
    .unwrap();
    db.execute(
        "INSERT INTO http_approval_bindings(approval_id, binding_digest, turn_state_version,
            decision_idempotency_key, decision_digest)
         VALUES (?1, 'scope', 2, 'decision-key', 'decision-digest')",
        [approval],
    )
    .unwrap();
    db.execute(
        "INSERT INTO audit_records(audit_id, occurred_at, trace_id, request_id, subject_id, session_id,
            turn_id, approval_id, action, resource, decision, details_digest, retention_until)
         VALUES ('approval-audit:' || ?1, ?2, 't','r','owner','s','turn', ?1,
            'approval.respond','turn','approved','decision-digest', ?2)",
        rusqlite::params![approval, AT],
    ).unwrap();
    db.execute(
        "INSERT INTO invocations(invocation_id, turn_id, kind, plugin_id, plugin_version, idempotency_key,
            request_digest, phase, side_effect_state, result_reference)
         VALUES (?1,'turn',?5,?6,'1',?2,?3,'Completed','Completed',?4)",
        rusqlite::params![id, approval, digest, format!("artifact:{id}:{digest}"), kind, plugin_id],
    ).unwrap();
    (id, digest)
}

#[test]
fn targeted_worker_artifact_is_exported_and_its_audit_survives_until_gc_is_scheduled() {
    let (_temp, store, db) = fixture();
    let (id, digest) = create_settled_artifact(&store, &db, "worker.notes", "Executor");
    assert!(store.session_deletion_artifacts(request()).is_err());
    db.execute(
        "INSERT INTO external_invocation_targets VALUES
           (?1, ?2, 'executor.save_note', 'save_note')",
        rusqlite::params![id, "a".repeat(64)],
    )
    .unwrap();
    db.execute(
        "UPDATE audit_records SET retention_until = '2000-01-01T00:00:00Z'",
        [],
    )
    .unwrap();
    assert_eq!(store.prune_expired_audit_records().unwrap(), 0);
    let proofs = store.session_deletion_artifacts(request()).unwrap();
    assert_eq!(proofs.len(), 1);
    let export = store
        .session_export_snapshot("s", "owner", 0, 1024 * 1024)
        .unwrap();
    assert_eq!(proofs, export.artifacts);
    store
        .prepare_session_deletion_with_artifacts(request(), &TOKEN, &proofs)
        .unwrap();
    // 确认阶段须固定已预览的包身份，原始 RPC 结果不提供可清理对象。
    db.execute(
        "UPDATE external_invocation_targets SET package_digest=?1",
        ["b".repeat(64)],
    )
    .unwrap();
    assert!(
        store
            .confirm_session_deletion_with_artifacts(request(), &TOKEN, ELIGIBLE, &proofs)
            .is_err()
    );
    db.execute(
        "UPDATE external_invocation_targets SET package_digest=?1",
        ["a".repeat(64)],
    )
    .unwrap();
    store
        .confirm_session_deletion_with_artifacts(request(), &TOKEN, ELIGIBLE, &proofs)
        .unwrap();
    let targets: i64 = db
        .query_row(
            "SELECT count(*) FROM external_invocation_targets",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(targets, 0);
    assert_eq!(
        db.query_row(
            "SELECT artifact_id, content_digest FROM session_artifact_gc_jobs",
            [],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
        )
        .unwrap(),
        (id, digest)
    );
}

#[test]
fn an_unlinked_legacy_queue_or_noncanonical_file_blocks_deletion() {
    let (_temp, store, db) = fixture();
    db.execute_batch(
        "INSERT INTO queue_entries (
             queue_entry_id, session_id, request_id, idempotency_key, queue_sequence, input_reference, state, admitted_at
         ) VALUES ('orphan', 's', 'old-r', 'old-k', 1, 'input', 'Completed', '2026-01-01T00:00:00Z');",
    ).unwrap();
    assert!(store.prepare_session_deletion(request(), &TOKEN).is_err());
    db.execute(
        "DELETE FROM queue_entries WHERE queue_entry_id='orphan'",
        [],
    )
    .unwrap();

    let digest = "d".repeat(64);
    store
        .create_attachment(
            "a",
            "owner",
            &format!("attachments/{digest}"),
            &digest,
            1,
            "text/plain",
            AT,
        )
        .unwrap();
    store
        .add_attachment_reference("a", "s", None, None, "legacy", AT)
        .unwrap();
    store.prepare_session_deletion(request(), &TOKEN).unwrap();
    db.execute(
        "UPDATE attachments SET storage_reference = 'attachments/../' || content_digest",
        [],
    )
    .unwrap();
    assert!(
        store
            .confirm_session_deletion(request(), &TOKEN, ELIGIBLE)
            .is_err()
    );
    assert!(store.prepare_session_deletion(request(), &[8; 32]).is_err());
    assert!(store.session_exists("s").unwrap());
}
