//! 过期审计清理的批次边界、旧时间戳和活跃恢复证据。

use codeagent_plugin_session_management::storage::{SessionDeletion, SqliteStore};
use rusqlite::{Connection, params};
use sha2::{Digest, Sha256};

const OLD: &str = "2000-01-01T06:00:00+06:00";
const FUTURE: &str = "2999-01-01T00:00:00Z";

#[test]
fn prunes_fixed_batches_without_guessing_at_legacy_dates() {
    let (_dir, store, raw) = fixture();
    for n in 0..260 {
        audit(&store, &format!("old-{n:03}"), "attachment.gc", OLD);
    }
    audit(&store, "recent", "attachment.gc", FUTURE);
    audit(&store, "legacy", "attachment.gc", "unknown");
    audit(&store, "relative", "attachment.gc", "now");
    assert_eq!(store.prune_expired_audit_records().unwrap(), 128);
    assert!(!exists(&raw, "old-127"));
    assert!(exists(&raw, "old-128"));
    assert_eq!(store.prune_expired_audit_records().unwrap(), 128);
    assert_eq!(store.prune_expired_audit_records().unwrap(), 4);
    assert_eq!(store.prune_expired_audit_records().unwrap(), 0);
    for id in ["recent", "legacy", "relative"] {
        assert!(exists(&raw, id));
    }
}

#[test]
fn preserves_live_approval_and_operational_receipts_without_holding_terminal_audit() {
    let (_dir, store, raw) = fixture();
    store
        .create_workspace("w", "u", "resources/storage", "p", OLD)
        .unwrap();
    store.create_session("s", "w", "p", OLD, OLD).unwrap();
    store
        .create_branch("b", "s", None, "genesis", "p", "{}", OLD)
        .unwrap();
    for (turn, state) in [("live", "Suspended"), ("done", "Completed")] {
        store
            .create_turn(turn, "s", "b", "initial", "p", "{}", "{}", "{}", OLD)
            .unwrap();
        raw.execute(
            "UPDATE turns SET state = ?1 WHERE turn_id = ?2",
            params![state, turn],
        )
        .unwrap();
        raw.execute(
            "INSERT INTO approval_requests(approval_id, subject_id, session_id, turn_id,
                    plugin_id, parameter_digest, risk_level, policy_version, state,
                    decision, expires_at, created_at)
             VALUES (?1, 'u', 's', ?1, 'p', 'digest', 'high', '1', 'Approved', 'approved', ?2, ?3)",
            params![turn, FUTURE, OLD],
        )
        .unwrap();
        raw.execute(
            "INSERT INTO http_approval_bindings(approval_id, turn_state_version, binding_digest,
                decision_idempotency_key, decision_digest)
             VALUES (?1, 0, 'binding', 'decision-id', 'digest')",
            [turn],
        )
        .unwrap();
        let id = format!("approval-audit:{turn}");
        audit(&store, &id, "approval.respond", OLD);
        raw.execute(
            "UPDATE audit_records SET session_id = 's', turn_id = ?1, approval_id = ?1,
                decision = 'approved' WHERE audit_id = ?2",
            params![turn, id],
        )
        .unwrap();
    }
    let backup = format!("manual-{}", "a".repeat(64));
    assert!(
        store
            .record_manual_backup_confirmation(&backup, "backup-request", "token-digest", || true)
            .unwrap()
    );
    assert!(
        store
            .record_manual_backup_publication(&backup, "snapshot-digest")
            .unwrap()
    );
    raw.execute(
        "UPDATE audit_records SET retention_until = ?1 WHERE action IN ('backup.create', 'backup.publish')",
        [OLD],
    )
    .unwrap();
    audit(&store, "deletion-audit", "session.delete", OLD);
    raw.execute(
        "INSERT INTO session_delete_receipts(session_id, command_digest, token_digest,
          resulting_version, expires_at) VALUES ('deleted', 'command', zeroblob(32), 1, 1)",
        [],
    )
    .unwrap();
    assert_eq!(store.prune_expired_audit_records().unwrap(), 2);
    assert!(exists(&raw, "approval-audit:live"));
    assert!(!exists(&raw, "approval-audit:done"));
    assert!(store.has_manual_backup_publication(&backup).unwrap());
    assert!(
        store
            .record_manual_backup_confirmation(&backup, "new-request", "new-token", || true)
            .is_err()
    );
    assert!(!exists(&raw, "deletion-audit"));
    assert!(store.create_session("deleted", "w", "p", OLD, OLD).is_err());
    raw.execute(
        "UPDATE turns SET state = 'Cancelled' WHERE turn_id = 'live'",
        [],
    )
    .unwrap();
    assert_eq!(store.prune_expired_audit_records().unwrap(), 1);
    assert!(!exists(&raw, "approval-audit:live"));
}

#[test]
fn preserves_only_an_expired_audit_still_needed_by_a_settled_artifact() {
    let (_dir, store, raw) = fixture();
    store
        .create_workspace("w", "u", "resources/storage", "p", OLD)
        .unwrap();
    store.create_session("s", "w", "p", OLD, OLD).unwrap();
    store
        .create_branch("b", "s", None, "genesis", "p", "{}", OLD)
        .unwrap();
    store
        .create_turn("t", "s", "b", "initial", "p", "{}", "{}", "{}", OLD)
        .unwrap();
    raw.execute(
        "UPDATE turns SET state = 'Completed' WHERE turn_id = 't'",
        [],
    )
    .unwrap();
    let approval = format!("approval-turn-{}", "a".repeat(32));
    let artifact = format!("{:x}", Sha256::digest(approval.as_bytes()));
    let content = "b".repeat(64);
    raw.execute(
        "INSERT INTO approval_requests(approval_id, subject_id, session_id, turn_id,
                plugin_id, parameter_digest, risk_level, policy_version, state,
                decision, expires_at, created_at)
         VALUES (?1, 'u', 's', 't', 'codeagent.tool.artifact', ?2,
                'high', '1', 'Approved', 'approved', ?3, ?3)",
        params![approval, content, OLD],
    )
    .unwrap();
    raw.execute(
        "INSERT INTO http_approval_bindings(approval_id, turn_state_version, binding_digest,
             decision_idempotency_key, decision_digest)
         VALUES (?1, 2, 'binding', 'decision-id', 'digest')",
        [&approval],
    )
    .unwrap();
    raw.execute(
        "INSERT INTO invocations(invocation_id, turn_id, kind, plugin_id, plugin_version,
                idempotency_key, request_digest, phase, side_effect_state, result_reference)
         VALUES (?1, 't', 'Tool', 'codeagent.tool.artifact', '1',
                  ?2, ?3, 'Completed', 'Completed', ?4)",
        params![
            artifact,
            approval,
            content,
            format!("artifact:{artifact}:{content}")
        ],
    )
    .unwrap();
    let proof_audit = format!("approval-audit:{approval}");
    for id in [&proof_audit, "unrelated-approval-audit"] {
        audit(&store, id, "approval.respond", OLD);
        raw.execute(
            "UPDATE audit_records SET session_id = 's', turn_id = 't', approval_id = ?1,
               decision = 'approved' WHERE audit_id = ?2",
            params![approval, id],
        )
        .unwrap();
    }
    let deletion = SessionDeletion {
        session_id: "s",
        owner_id: "u",
        expected_version: 0,
        request_id: "test-delete",
        idempotency_key: "test-id",
    };
    assert_eq!(store.session_deletion_artifacts(deletion).unwrap().len(), 1);
    assert_eq!(store.prune_expired_audit_records().unwrap(), 1);
    assert!(exists(&raw, &proof_audit));
    assert!(!exists(&raw, "unrelated-approval-audit"));
    assert_eq!(store.session_deletion_artifacts(deletion).unwrap().len(), 1);
    raw.execute(
        "DELETE FROM invocations WHERE invocation_id = ?1",
        [&artifact],
    )
    .unwrap();
    assert_eq!(store.prune_expired_audit_records().unwrap(), 1);
    assert!(!exists(&raw, &proof_audit));
}

fn fixture() -> (tempfile::TempDir, SqliteStore, Connection) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("audit-retention.sqlite");
    let store = SqliteStore::open(&path).unwrap();
    let observer = Connection::open(&path).unwrap();
    (dir, store, observer)
}

fn audit(store: &SqliteStore, id: &str, action: &str, retention: &str) {
    store
        .append_audit(
            id, OLD, id, id, "u", action, id, "test", "digest", retention,
        )
        .unwrap();
}

fn exists(raw: &Connection, id: &str) -> bool {
    raw.query_row(
        "SELECT EXISTS(SELECT 1 FROM audit_records WHERE audit_id = ?1)",
        [id],
        |row| row.get(0),
    )
    .unwrap()
}
