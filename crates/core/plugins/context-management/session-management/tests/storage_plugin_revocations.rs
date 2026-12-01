//! 撤销投影只修复当前缺失审计，精确重放不覆盖原始事实。

use codeagent_plugin_session_management::storage::{PluginRevocation, SqliteStore, StorageError};
use rusqlite::Connection;

#[test]
fn signed_lineage_projection_is_atomic_and_idempotent() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("state.sqlite");
    let store = SqliteStore::open(&file).unwrap();
    let independent = Connection::open(file).unwrap();
    let package = "a".repeat(64);
    let manifest = "b".repeat(64);
    let signature = "c".repeat(64);
    let revoked = PluginRevocation {
        plugin_id: "fixture.plugin",
        version: "1.0.0",
        host_api_range: "^1",
        runtime_kind: "worker",
        replace_policy: "allowlisted",
        manifest_sha256: &manifest,
        signature_sha256: &signature,
        package_sha256: &package,
        state_schema_sha256: None,
        storage_reference: "plugins/fixture/package.zip",
        reason: "publisher withdrew release",
        revoked_at_unix_seconds: 1_700_000_000,
        emergency: false,
    };
    independent
        .execute_batch(
            "CREATE TRIGGER fail_revocation_audit BEFORE INSERT ON audit_records
         WHEN NEW.action='plugin.revoke' BEGIN SELECT RAISE(ABORT,'injected'); END;",
        )
        .unwrap();
    assert!(store.project_plugin_revocation(revoked).is_err());
    let count: i64 = independent
        .query_row("SELECT COUNT(*) FROM plugin_versions", [], |row| row.get(0))
        .unwrap();
    assert_eq!(count, 0);
    independent
        .execute_batch("DROP TRIGGER fail_revocation_audit")
        .unwrap();
    assert!(store.project_plugin_revocation(revoked).unwrap());
    assert!(!store.project_plugin_revocation(revoked).unwrap());
    assert!(matches!(
        store.project_plugin_revocation(PluginRevocation {
            reason: "changed reason",
            ..revoked
        }),
        Err(StorageError::Conflict(_)),
    ));
    let stored: (i64, i64, i64) = independent
        .query_row(
            "SELECT (SELECT COUNT(*) FROM plugin_revocations),
                (SELECT COUNT(*) FROM audit_records WHERE action='plugin.revoke'),
                (SELECT COUNT(*) FROM notifications WHERE category='security')",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .unwrap();
    assert_eq!(stored, (1, 1, 1));
    assert!(matches!(
        store.project_plugin_revocation(PluginRevocation {
            emergency: true,
            ..revoked
        }),
        Err(StorageError::Conflict(_)),
    ));
    let notice = store
        .list_owner_notifications("local-user", None, 10)
        .unwrap()
        .pop()
        .unwrap();
    assert_eq!(notice.severity, "error");
}

#[test]
fn emergency_revocation_and_redacted_p0_notice_commit_or_roll_back_together() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("state.sqlite");
    let store = SqliteStore::open(&file).unwrap();
    let db = Connection::open(file).unwrap();
    let revoked = PluginRevocation {
        plugin_id: "private.plugin",
        version: "2.1.0",
        host_api_range: "^1",
        runtime_kind: "wasm",
        replace_policy: "fixed",
        manifest_sha256: &"d".repeat(64),
        signature_sha256: &"e".repeat(64),
        package_sha256: &"f".repeat(64),
        state_schema_sha256: None,
        storage_reference: "private/package.zip",
        reason: "sensitive incident evidence",
        revoked_at_unix_seconds: 1_700_000_001,
        emergency: true,
    };
    db.execute_batch(
        "CREATE TRIGGER fail_emergency_notice BEFORE INSERT ON notifications
         BEGIN SELECT RAISE(ABORT,'injected'); END;",
    )
    .unwrap();
    assert!(store.project_plugin_revocation(revoked).is_err());
    assert!(store.projected_plugin_revocations().unwrap().is_empty());
    assert!(
        store
            .list_owner_notifications("local-user", None, 10)
            .unwrap()
            .is_empty()
    );
    let audit_count: i64 = db
        .query_row("SELECT count(*) FROM audit_records", [], |row| row.get(0))
        .unwrap();
    assert_eq!(audit_count, 0);
    db.execute_batch("DROP TRIGGER fail_emergency_notice")
        .unwrap();

    assert!(store.project_plugin_revocation(revoked).unwrap());
    assert!(!store.project_plugin_revocation(revoked).unwrap());
    assert!(matches!(
        store.project_plugin_revocation(PluginRevocation {
            emergency: false,
            ..revoked
        }),
        Err(StorageError::Conflict(_)),
    ));
    let action: String = db
        .query_row("SELECT action FROM audit_records", [], |row| row.get(0))
        .unwrap();
    assert_eq!(action, "plugin.emergency_revoke");
    let notices = store
        .list_owner_notifications("local-user", None, 10)
        .unwrap();
    assert_eq!(notices.len(), 1);
    let notice = &notices[0];
    assert_eq!(notice.category, "security");
    assert_eq!(notice.severity, "p0");
    assert_eq!(notice.title, "签名插件版本已紧急撤销");
    assert!(notice.session_id.is_none() && notice.turn_id.is_none());
    let visible = serde_json::to_string(notice).unwrap();
    assert!(!visible.contains("private.plugin"));
    assert!(!visible.contains("private/package.zip"));
    assert!(!visible.contains("sensitive incident evidence"));
}
