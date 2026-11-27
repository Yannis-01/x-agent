//! 核对不可变选版和可独立增长的业务状态。

use super::*;
use codeagent_plugin_session_management::storage::{
    PluginAdminMigrationEvidence, PluginAdminPublication, PluginAdminSelection,
};

#[test]
fn recovers_stateful_disable_and_requires_exact_proof_to_reenable() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("retained.sqlite");
    let store = SqliteStore::open(&path).unwrap();
    let base = store.initialize_plugin_state(SOURCE, b"{}").unwrap();
    let disable = PluginAdminIntent {
        action: "disable",
        target_version: SOURCE.plugin_version,
        package_sha256: SOURCE.package_sha256,
        expected_revision: 0,
        ..INTENT
    };
    let command_digest = disable.command_digest().unwrap();
    assert_eq!(
        store.begin_plugin_admin(disable, || true).unwrap(),
        PluginAdminAdmission::New
    );
    let selection = PluginAdminSelection {
        revision: 1,
        active: None,
        previous: Some((SOURCE.plugin_version, SOURCE.package_sha256)),
    };
    let receipt = encode(disable, selection);
    assert!(store.commit_plugin_admin(disable, &receipt, 1).is_err());
    drop(store);

    let store = SqliteStore::open(&path).unwrap();
    let pending = store.pending_plugin_admins("").unwrap().pop().unwrap();
    let proof = PluginAdminPublication {
        command_digest: &command_digest,
        selection,
    };
    assert!(
        !store
            .reconcile_plugin_admin(&pending, selection, None)
            .unwrap()
    );
    assert!(
        store
            .reconcile_plugin_admin_with_migration(
                &pending,
                selection,
                Some(proof),
                Some(PluginAdminMigrationEvidence {
                    state_sha256: &base.state_sha256,
                    verifier: &|src_schema, input, dst_schema, output| {
                        src_schema == SOURCE_SCHEMA
                            && dst_schema == SOURCE_SCHEMA
                            && input == b"{}"
                            && output == b"{}"
                    },
                }),
            )
            .unwrap()
    );
    assert_eq!(
        store
            .latest_committed_plugin_state_migration_revision(SOURCE.plugin_id)
            .unwrap(),
        None
    );
    assert_eq!(
        store
            .latest_committed_plugin_state_revision(SOURCE.plugin_id)
            .unwrap(),
        Some(1)
    );
    assert_eq!(
        store
            .verify_committed_plugin_state_selection(proof, SOURCE, &base.state_sha256,)
            .unwrap(),
        base
    );
    assert!(
        store
            .verify_committed_plugin_state_selection(
                PluginAdminPublication {
                    selection: PluginAdminSelection {
                        active: selection.previous,
                        ..selection
                    },
                    ..proof
                },
                SOURCE,
                &base.state_sha256,
            )
            .is_err()
    );
    let enable = PluginAdminIntent {
        action: "rollback",
        request_id: "restore",
        idempotency_key: "restore",
        expected_revision: 1,
        ..disable
    };
    let restore = PluginAdminSelection {
        revision: 2,
        active: selection.previous,
        previous: None,
    };
    assert_eq!(
        store.begin_plugin_admin(enable, || true).unwrap(),
        PluginAdminAdmission::New
    );
    assert!(
        store
            .commit_plugin_admin_with_migration(
                enable,
                &encode(enable, restore),
                2,
                Some(TARGET_SCHEMA)
            )
            .is_err()
    );
    store
        .commit_plugin_admin_with_migration(
            enable,
            &encode(enable, restore),
            2,
            Some(&base.state_sha256),
        )
        .unwrap();
    let enable_digest = enable.command_digest().unwrap();
    assert_eq!(
        store
            .latest_committed_plugin_state_revision(SOURCE.plugin_id)
            .unwrap(),
        Some(2)
    );
    assert_eq!(
        store
            .verify_committed_plugin_state_selection(
                PluginAdminPublication {
                    command_digest: &enable_digest,
                    selection: restore,
                },
                SOURCE,
                &base.state_sha256,
            )
            .unwrap(),
        base
    );
    assert!(
        store
            .verify_committed_plugin_state_selection(
                PluginAdminPublication {
                    selection: restore,
                    ..proof
                },
                SOURCE,
                &base.state_sha256,
            )
            .is_err()
    );
}

#[test]
fn migration_captures_business_head_and_a_later_write_does_not_change_historical_evidence() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("migration-head.sqlite");
    let store = SqliteStore::open(&path).unwrap();
    let db = Connection::open(path).unwrap();
    let initial = store.initialize_plugin_state(SOURCE, b"{}").unwrap();
    let latest = br#"{"notes":1}"#;
    head(&db, SOURCE, 1, latest);
    let command_digest = INTENT.command_digest().unwrap();
    let scope = command(&command_digest);
    assert_eq!(
        store.begin_plugin_admin(INTENT, || true).unwrap(),
        PluginAdminAdmission::New
    );
    let captured = store.begin_plugin_state_migration(scope).unwrap();
    assert_eq!(captured.json, latest);
    let candidate = br#"{"renamed":1}"#;
    let sha = format!("{:x}", Sha256::digest(candidate));
    store
        .stage_plugin_state_migration(scope, candidate, &sha)
        .unwrap();
    // 内容没变但业务 revision 已前进。待提交迁移不能覆盖它。
    head(&db, SOURCE, 2, latest);
    assert!(
        store
            .stage_plugin_state_migration(scope, candidate, &sha)
            .is_err()
    );
    assert!(
        store
            .commit_plugin_admin_with_migration(INTENT, &result(SOURCE), 4, Some(&sha))
            .is_err()
    );
    assert!(store.load_plugin_state(TARGET).unwrap().is_none());
    head(&db, SOURCE, 1, latest);
    store
        .commit_plugin_admin_with_migration(INTENT, &result(SOURCE), 4, Some(&sha))
        .unwrap();
    head(&db, SOURCE, 3, br#"{"notes":3}"#);
    assert_eq!(
        store
            .verify_committed_plugin_state_migration(scope, 4, &sha)
            .unwrap()
            .json,
        candidate
    );
    store
        .validate_plugin_state_rollback(TARGET, SOURCE)
        .unwrap();

    let rollback = PluginAdminIntent {
        action: "rollback",
        target_version: SOURCE.plugin_version,
        package_sha256: SOURCE.package_sha256,
        request_id: "rollback",
        idempotency_key: "rollback",
        expected_revision: 4,
        ..INTENT
    };
    let selection = PluginAdminSelection {
        revision: 5,
        active: Some((SOURCE.plugin_version, SOURCE.package_sha256)),
        previous: Some((TARGET.plugin_version, TARGET.package_sha256)),
    };
    assert_eq!(
        store.begin_plugin_admin(rollback, || true).unwrap(),
        PluginAdminAdmission::New
    );
    store
        .commit_plugin_admin_with_migration(
            rollback,
            &encode(rollback, selection),
            5,
            Some(&initial.state_sha256),
        )
        .unwrap();
    assert_eq!(
        store
            .latest_committed_plugin_state_revision(SOURCE.plugin_id)
            .unwrap(),
        Some(5)
    );
    let rollback_digest = rollback.command_digest().unwrap();
    let rollback_proof = PluginAdminPublication {
        command_digest: &rollback_digest,
        selection,
    };
    assert_eq!(
        store
            .verify_committed_plugin_state_selection(rollback_proof, SOURCE, &initial.state_sha256,)
            .unwrap(),
        initial
    );
    assert!(
        store
            .verify_committed_plugin_state_selection(
                PluginAdminPublication {
                    selection: PluginAdminSelection {
                        previous: None,
                        ..selection
                    },
                    ..rollback_proof
                },
                SOURCE,
                &initial.state_sha256,
            )
            .is_err()
    );
    assert_eq!(
        store
            .load_plugin_business_state(SOURCE)
            .unwrap()
            .unwrap()
            .state
            .json,
        br#"{"notes":3}"#
    );
}

#[test]
fn upgrades_legacy_migration_proof_but_rejects_a_missing_captured_source_after_upgrade() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("legacy-migration-proof.sqlite");
    let store = SqliteStore::open(&path).unwrap();
    store.initialize_plugin_state(SOURCE, b"{}").unwrap();
    let command_digest = INTENT.command_digest().unwrap();
    let scope = command(&command_digest);
    store.begin_plugin_admin(INTENT, || true).unwrap();
    store.begin_plugin_state_migration(scope).unwrap();
    let candidate = br#"{"renamed":1}"#;
    let sha = format!("{:x}", Sha256::digest(candidate));
    store
        .stage_plugin_state_migration(scope, candidate, &sha)
        .unwrap();
    store
        .commit_plugin_admin_with_migration(INTENT, &result(SOURCE), 4, Some(&sha))
        .unwrap();
    drop(store);

    // 模拟旧库只记录迁移输入摘要，且使用版本基准作为迁移源。
    let db = Connection::open(&path).unwrap();
    db.execute_batch(
        "DROP TABLE plugin_state_migration_sources;
         DROP TABLE plugin_state_selection_receipts;
         DELETE FROM _sqlx_migrations WHERE version=24;",
    )
    .unwrap();
    drop(db);

    let store = SqliteStore::open(&path).unwrap();
    assert_eq!(
        store
            .verify_committed_plugin_state_migration(scope, 4, &sha)
            .unwrap()
            .json,
        candidate
    );
    let db = Connection::open(&path).unwrap();
    db.execute("DELETE FROM plugin_state_migration_sources", [])
        .unwrap();
    assert!(
        store
            .verify_committed_plugin_state_migration(scope, 4, &sha)
            .is_err()
    );
}

fn head(db: &Connection, pin: PluginStatePin<'_>, revision: i64, body: &[u8]) {
    db.execute(
        "INSERT INTO plugin_private_state_heads(plugin_id,plugin_version,package_sha256,revision,state_sha256,state_json)
         VALUES(?1,?2,?3,?4,?5,?6) ON CONFLICT(plugin_id,plugin_version,package_sha256) DO UPDATE
         SET revision=excluded.revision,state_sha256=excluded.state_sha256,state_json=excluded.state_json",
        rusqlite::params![pin.plugin_id, pin.plugin_version, pin.package_sha256,
            revision, format!("{:x}", Sha256::digest(body)), body],
    ).unwrap();
}

fn encode(intent: PluginAdminIntent<'_>, selection: PluginAdminSelection<'_>) -> String {
    json!({
        "state": "applied", "action": intent.action,
        "target_version": intent.target_version, "package_sha256": intent.package_sha256,
        "plugin_id": intent.plugin_id, "revision": selection.revision,
        "active_version": selection.active.map(|(version, _)| version),
        "active_package_sha256": selection.active.map(|(_, package)| package),
        "previous_version": selection.previous.map(|(version, _)| version),
        "previous_package_sha256": selection.previous.map(|(_, package)| package),
    })
    .to_string()
}
