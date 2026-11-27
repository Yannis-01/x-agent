//! 附件回收与活动引用共享事务约束。

use codeagent_plugin_session_management::storage::{AttachmentCleanupOutcome, SqliteStore};
use rusqlite::Connection;

#[path = "storage_attachment_gc/references.rs"]
mod references;

const CREATED: &str = "2026-11-22T00:00:00Z";
const ELIGIBLE: &str = "2026-11-23T00:00:00Z";
const DIGEST: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

fn fixture(reference: &str) -> (tempfile::TempDir, SqliteStore, Connection) {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("storage.sqlite");
    let store = SqliteStore::open(&path).unwrap();
    store
        .create_workspace("w", "owner", "resources/storage", "p", CREATED)
        .unwrap();
    store
        .create_session("s", "w", "p", CREATED, CREATED)
        .unwrap();
    let canonical = format!("attachments/{DIGEST}");
    store
        .create_attachment("a", "owner", &canonical, DIGEST, 5, "text/plain", CREATED)
        .unwrap();
    store
        .add_attachment_reference("a", "s", None, None, "message", CREATED)
        .unwrap();
    store
        .remove_attachment_reference("a", "s", "message", ELIGIBLE)
        .unwrap();
    let database = Connection::open(path).unwrap();
    if reference != canonical {
        // 直接写入旧版允许的格式，模拟磁盘上已有的历史数据。
        database
            .execute("UPDATE attachments SET storage_reference = ?1", [reference])
            .unwrap();
    }
    (directory, store, database)
}

fn current_job(connection: &Connection) -> String {
    connection
        .query_row("SELECT state FROM attachment_gc_jobs", [], |row| row.get(0))
        .unwrap()
}

#[test]
fn a_new_reference_withdraws_the_previous_gc_job_and_can_be_released_again() {
    let (_directory, store, database) = fixture(&format!("attachments/{DIGEST}"));
    store
        .add_attachment_reference("a", "s", None, None, "message", CREATED)
        .unwrap();
    assert_eq!(current_job(&database), "Cancelled");
    store
        .remove_attachment_reference("a", "s", "message", ELIGIBLE)
        .unwrap();
    assert_eq!(current_job(&database), "Pending");
}

#[test]
fn duplicate_legacy_jobs_do_not_allow_two_claims_for_the_same_file() {
    let (_directory, store, database) = fixture(&format!("attachments/{DIGEST}"));
    database
        .execute(
            "INSERT INTO attachment_gc_jobs(job_id, attachment_id, eligible_at, state)
         VALUES ('legacy', 'a', ?1, 'Pending')",
            [ELIGIBLE],
        )
        .unwrap();
    let claim = store.claim_attachment_gc(ELIGIBLE).unwrap().unwrap();
    assert_eq!(claim.file_name(), DIGEST);
    assert!(store.claim_attachment_gc(ELIGIBLE).unwrap().is_none());
}

#[test]
fn claimed_gc_fences_references_and_stale_attempts() {
    let (_directory, store, database) = fixture(&format!("attachments/{DIGEST}"));
    let retry_at = "2026-11-23T00:00:01Z";
    assert!(
        store
            .claim_attachment_gc("2026-11-22T23:59:59Z")
            .unwrap()
            .is_none()
    );
    let claim = store.claim_attachment_gc(ELIGIBLE).unwrap().unwrap();
    assert!(
        store
            .add_attachment_reference("a", "s", None, None, "message", ELIGIBLE)
            .is_err()
    );
    store
        .defer_attachment_gc(&claim, ELIGIBLE, retry_at)
        .unwrap();
    assert!(store.claim_attachment_gc(ELIGIBLE).unwrap().is_none());
    let retry = store.claim_attachment_gc(retry_at).unwrap().unwrap();
    assert!(store.finish_attachment_gc(&claim, retry_at).is_err());
    store.finish_attachment_gc(&retry, retry_at).unwrap();
    assert!(store.claim_attachment_gc(retry_at).unwrap().is_none());
    let audits: i64 = database.query_row(
        "SELECT COUNT(*) FROM audit_records WHERE action = 'attachment.gc' AND decision IN ('retry', 'removed')",
        [], |row| row.get(0),
    ).unwrap();
    assert_eq!(audits, 2);
}

#[test]
fn gc_rejects_noncanonical_paths_and_counts_contradicting_live_references() {
    let (_directory, store, _database) = fixture("../outside.txt");
    assert!(store.claim_attachment_gc(ELIGIBLE).unwrap().is_none());

    let (_directory, store, database) = fixture(&format!("attachments/{DIGEST}"));
    database.execute(
        "INSERT INTO attachment_references(attachment_id, session_id, reference_kind, created_at)
         VALUES ('a', 's', 'unexpected', ?1)",
        [ELIGIBLE],
    ).unwrap();
    assert!(store.claim_attachment_gc(ELIGIBLE).unwrap().is_none());
}

#[test]
fn a_claimed_path_cannot_gain_an_alias_while_the_file_may_be_removing() {
    let reference = format!("attachments/{DIGEST}");
    let (_directory, store, _database) = fixture(&reference);
    let _claim = store.claim_attachment_gc(ELIGIBLE).unwrap().unwrap();
    let alias = "b".repeat(64);
    assert!(
        store
            .create_attachment(
                "different",
                "owner",
                &reference,
                &alias,
                5,
                "text/plain",
                ELIGIBLE
            )
            .is_err()
    );
}

#[test]
fn ambiguous_legacy_references_block_gc_without_rewriting_existing_metadata() {
    for reference in [
        format!("attachments/../attachments/{DIGEST}"),
        format!("attachments/.\\{DIGEST}"),
        format!("attachments/{DIGEST}."),
    ] {
        let (_directory, store, database) = fixture(&format!("attachments/{DIGEST}"));
        database
            .execute(
                "INSERT INTO attachments (
                 attachment_id, owner_id, storage_reference, content_digest,
                 size_bytes, media_type, state, created_at
             ) VALUES ('legacy', 'owner', ?1, ?2, 5, 'text/plain', 'Available', ?3)",
                rusqlite::params![reference, "b".repeat(64), CREATED],
            )
            .unwrap();

        assert!(
            store.claim_attachment_gc(ELIGIBLE).unwrap().is_none(),
            "{reference}"
        );
        let unchanged: String = database
            .query_row(
                "SELECT storage_reference FROM attachments WHERE attachment_id = 'legacy'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(unchanged, reference);
        assert_eq!(current_job(&database), "Pending");
    }
}

#[test]
fn new_registrations_require_a_canonical_reference_for_the_exact_digest() {
    let store = SqliteStore::open_in_memory().unwrap();
    for reference in [
        format!("attachments/../attachments/{DIGEST}"),
        format!("attachments/{}", "b".repeat(64)),
    ] {
        assert!(
            store
                .create_attachment("a", "owner", &reference, DIGEST, 5, "text/plain", CREATED)
                .is_err()
        );
    }
    store
        .create_attachment(
            "a",
            "owner",
            &format!("attachments/{DIGEST}"),
            DIGEST,
            5,
            "text/plain",
            CREATED,
        )
        .unwrap();
}

#[test]
fn rediscovered_legacy_alias_blocks_completion_and_interrupted_claim_recovery() {
    let reference = format!("attachments/{DIGEST}");
    let (_directory, store, database) = fixture(&reference);
    let claim = store.claim_attachment_gc(ELIGIBLE).unwrap().unwrap();
    database
        .execute(
            "INSERT INTO attachments (
             attachment_id, owner_id, storage_reference, content_digest,
             size_bytes, media_type, state, created_at
         ) VALUES ('legacy', 'owner', ?1, 'opaque-legacy-hash', 5, 'text/plain', 'Available', ?2)",
            rusqlite::params![format!("attachments/./{DIGEST}"), CREATED],
        )
        .unwrap();
    store
        .add_attachment_reference("legacy", "s", None, None, "message", ELIGIBLE)
        .unwrap();
    assert!(store.finish_attachment_gc(&claim, ELIGIBLE).is_err());
    let recovered = store.recover_attachment_gc_claims().unwrap();
    assert_eq!(recovered.requeued, 0);
    assert_eq!(recovered.inconsistent, 1);
    assert_eq!(current_job(&database), "Claimed");
}

#[test]
fn gc_rejects_a_digest_with_extra_bytes_after_a_null_character() {
    let (_directory, store, database) = fixture(&format!("attachments/{DIGEST}"));
    database
        .execute(
            "UPDATE attachments SET content_digest = content_digest || char(0) || '/nested',
         storage_reference = storage_reference || char(0) || '/nested'",
            [],
        )
        .unwrap();
    assert!(store.claim_attachment_gc(ELIGIBLE).unwrap().is_none());
}

#[test]
fn startup_requeues_a_claim_without_reopening_reference_registration() {
    let (directory, store, database) = fixture(&format!("attachments/{DIGEST}"));
    let interrupted = store.claim_attachment_gc(ELIGIBLE).unwrap().unwrap();
    drop(store);

    let reopened = SqliteStore::open(directory.path().join("storage.sqlite")).unwrap();
    let report = reopened.recover_attachment_gc_claims().unwrap();
    assert_eq!(report.requeued, 1);
    assert_eq!(report.inconsistent, 0);
    assert_eq!(current_job(&database), "Pending");
    assert_eq!(reopened.recover_attachment_gc_claims().unwrap().requeued, 0);
    assert!(
        reopened
            .add_attachment_reference("a", "s", None, None, "message", ELIGIBLE)
            .is_err()
    );
    let recovered = reopened.claim_attachment_gc(ELIGIBLE).unwrap().unwrap();
    assert_eq!(recovered.file_name(), DIGEST);
    assert!(
        reopened
            .finish_attachment_gc(&interrupted, ELIGIBLE)
            .is_err()
    );
    reopened.finish_attachment_gc(&recovered, ELIGIBLE).unwrap();
}

#[test]
fn a_claim_with_a_conflicting_reference_is_reported_and_stays_fenced() {
    let (_directory, store, database) = fixture(&format!("attachments/{DIGEST}"));
    let _claim = store.claim_attachment_gc(ELIGIBLE).unwrap().unwrap();
    database.execute(
        "INSERT INTO attachment_references(attachment_id, session_id, reference_kind, created_at)
         VALUES ('a', 's', 'unexpected', ?1)",
        [ELIGIBLE],
    ).unwrap();
    let report = store.recover_attachment_gc_claims().unwrap();
    assert_eq!(report.requeued, 0);
    assert_eq!(report.inconsistent, 1);
    assert_eq!(current_job(&database), "Claimed");
    assert!(store.claim_attachment_gc(ELIGIBLE).unwrap().is_none());
}

#[test]
fn sweep_runs_managed_callback_without_the_write_lock_and_persists_retry() {
    let (_directory, store, database) = fixture(&format!("attachments/{DIGEST}"));
    let retry_at = "2026-11-23T00:00:30Z";
    let report = store
        .sweep_attachment_gc(
            ELIGIBLE,
            retry_at,
            || false,
            |name| {
                assert_eq!(name, DIGEST);
                // 回调运行时其他事务仍可写入，同时认领阻止新引用。
                store
                    .create_workspace("another", "owner", "another", "p", ELIGIBLE)
                    .unwrap();
                assert!(
                    store
                        .add_attachment_reference("a", "s", None, None, "message", ELIGIBLE)
                        .is_err()
                );
                AttachmentCleanupOutcome::Retry
            },
        )
        .unwrap();
    assert_eq!(report.deferred, 1);
    assert_eq!(report.removed, 0);
    assert_eq!(current_job(&database), "Pending");
    assert!(store.claim_attachment_gc(ELIGIBLE).unwrap().is_none());

    let cancelled = store
        .sweep_attachment_gc(
            retry_at,
            "2026-11-23T00:01:00Z",
            || true,
            |_| panic!("a cancelled sweep must not execute the managed file operation"),
        )
        .unwrap();
    assert_eq!(cancelled.deferred, 0);
    assert_eq!(cancelled.removed, 0);
    assert_eq!(current_job(&database), "Pending");
}

#[test]
fn cancellation_after_claim_puts_the_job_back_without_running_the_handler() {
    let (_directory, store, database) = fixture(&format!("attachments/{DIGEST}"));
    let mut passed = false;
    let report = store
        .sweep_attachment_gc(
            ELIGIBLE,
            "2026-11-23T00:01:00Z",
            || std::mem::replace(&mut passed, true),
            |_| panic!("a cancelled sweep must not execute the managed file operation"),
        )
        .unwrap();
    assert_eq!(report.removed + report.deferred, 0);
    assert_eq!(current_job(&database), "Pending");
    assert!(
        store
            .add_attachment_reference("a", "s", None, None, "message", ELIGIBLE)
            .is_err()
    );
    assert!(store.claim_attachment_gc(ELIGIBLE).unwrap().is_some());
}

#[test]
fn each_sweep_processes_at_most_one_bounded_batch() {
    let store = SqliteStore::open_in_memory().unwrap();
    store
        .create_workspace("w", "owner", "resources/storage", "p", CREATED)
        .unwrap();
    store
        .create_session("s", "w", "p", CREATED, CREATED)
        .unwrap();
    for index in 0..33 {
        let id = format!("attachment-{index}");
        let digest = format!("{index:064x}");
        store
            .create_attachment(
                &id,
                "owner",
                &format!("attachments/{digest}"),
                &digest,
                5,
                "text/plain",
                CREATED,
            )
            .unwrap();
        store
            .add_attachment_reference(&id, "s", None, None, "message", CREATED)
            .unwrap();
        store
            .remove_attachment_reference(&id, "s", "message", ELIGIBLE)
            .unwrap();
    }
    let run = || {
        store
            .sweep_attachment_gc(
                ELIGIBLE,
                "2026-11-23T00:01:00Z",
                || false,
                |_| AttachmentCleanupOutcome::Removed,
            )
            .unwrap()
    };
    assert_eq!(run().removed, 32);
    assert_eq!(run().removed, 1);
    assert_eq!(run().removed, 0);
}
