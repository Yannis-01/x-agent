//! 验证版本隔离以及迁移、切流证明和审计的事务边界。

use codeagent_plugin_session_management::storage::{
    MAX_PLUGIN_STATE_BYTES, PluginAdminAdmission, PluginAdminIntent, PluginStateMigration,
    PluginStatePin, SqliteStore,
};
use rusqlite::Connection;
use serde_json::json;
use sha2::{Digest, Sha256};

#[path = "storage_plugin_state/retained.rs"]
mod retained;

const SOURCE_PACKAGE: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const TARGET_PACKAGE: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const SOURCE_SCHEMA: &str = "cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc";
const TARGET_SCHEMA: &str = "dddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddd";
const CONFIRMATION: &str = "eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee";
const SOURCE: PluginStatePin<'static> = PluginStatePin {
    plugin_id: "fixture.worker",
    plugin_version: "1.0.0",
    package_sha256: SOURCE_PACKAGE,
    schema_sha256: SOURCE_SCHEMA,
};
const TARGET: PluginStatePin<'static> = PluginStatePin {
    plugin_id: "fixture.worker",
    plugin_version: "2.0.0",
    package_sha256: TARGET_PACKAGE,
    schema_sha256: TARGET_SCHEMA,
};
const INTENT: PluginAdminIntent<'static> = PluginAdminIntent {
    action: "upgrade",
    plugin_id: TARGET.plugin_id,
    target_version: TARGET.plugin_version,
    package_sha256: TARGET.package_sha256,
    expected_revision: 3,
    request_id: "migration-request",
    idempotency_key: "migration-key",
    confirmation_digest: CONFIRMATION,
    subject_id: "local-user",
    device_id: None,
};

fn command(digest: &str) -> PluginStateMigration<'_> {
    PluginStateMigration {
        command_digest: digest,
        source: SOURCE,
        target: TARGET,
        expected_revision: INTENT.expected_revision,
    }
}

fn result(prior: PluginStatePin<'_>) -> String {
    json!({
        "state": "applied", "action": INTENT.action,
        "target_version": TARGET.plugin_version, "package_sha256": TARGET_PACKAGE,
        "plugin_id": TARGET.plugin_id, "revision": 4,
        "active_version": TARGET.plugin_version, "active_package_sha256": TARGET_PACKAGE,
        "previous_version": prior.plugin_version, "previous_package_sha256": prior.package_sha256,
    })
    .to_string()
}

#[test]
fn snapshots_are_bounded_and_immutable_with_exact_schema_and_package_identity() {
    let store = SqliteStore::open_in_memory().unwrap();
    assert!(
        store
            .initialize_plugin_state(SOURCE, b"unstructured")
            .is_err()
    );
    assert!(
        store
            .initialize_plugin_state(SOURCE, &vec![b' '; MAX_PLUGIN_STATE_BYTES + 1])
            .is_err()
    );
    assert!(store.load_plugin_state(SOURCE).unwrap().is_none());
    let initial = store
        .initialize_plugin_state(SOURCE, br#"{"cache":1}"#)
        .unwrap();
    assert_eq!(
        store
            .initialize_plugin_state(SOURCE, br#"{"cache":1}"#)
            .unwrap(),
        initial
    );
    assert!(
        store
            .initialize_plugin_state(SOURCE, br#"{"cache":2}"#)
            .is_err()
    );
    assert!(
        store
            .load_plugin_state(PluginStatePin {
                schema_sha256: TARGET_SCHEMA,
                ..SOURCE
            })
            .is_err()
    );
    assert!(
        store
            .load_plugin_state(PluginStatePin {
                package_sha256: TARGET_PACKAGE,
                ..SOURCE
            })
            .unwrap()
            .is_none()
    );
}

#[test]
fn only_a_confirmed_exact_command_can_stage_one_immutable_candidate() {
    let store = SqliteStore::open_in_memory().unwrap();
    let digest = INTENT.command_digest().unwrap();
    let scope = command(&digest);
    assert!(store.begin_plugin_state_migration(scope).is_err());
    assert_eq!(
        store.begin_plugin_admin(INTENT, || true).unwrap(),
        PluginAdminAdmission::New
    );
    assert!(store.begin_plugin_state_migration(scope).is_err());
    let original = store.initialize_plugin_state(SOURCE, b"{}").unwrap();
    assert_eq!(store.begin_plugin_state_migration(scope).unwrap(), original);
    assert!(store.initialize_plugin_state(TARGET, b"{}").is_err());
    let candidate = br#"{"cache":{"count":1}}"#;
    let candidate_sha = format!("{:x}", Sha256::digest(candidate));
    assert!(
        store
            .stage_plugin_state_migration(scope, candidate, &original.state_sha256)
            .is_err()
    );
    let alternate = PluginStateMigration {
        target: PluginStatePin {
            schema_sha256: SOURCE_SCHEMA,
            ..TARGET
        },
        ..scope
    };
    assert!(
        store
            .stage_plugin_state_migration(alternate, candidate, &candidate_sha)
            .is_err()
    );
    store
        .stage_plugin_state_migration(scope, candidate, &candidate_sha)
        .unwrap();
    store
        .stage_plugin_state_migration(scope, candidate, &candidate_sha)
        .unwrap();
    assert!(
        store
            .stage_plugin_state_migration(scope, b"{}", &original.state_sha256)
            .is_err()
    );
    assert!(store.load_plugin_state(TARGET).unwrap().is_none());
    assert!(
        store
            .validate_plugin_state_rollback(TARGET, SOURCE)
            .is_err()
    );
    store.reject_plugin_admin(INTENT, "unavailable").unwrap();
    assert!(store.load_plugin_state(TARGET).unwrap().is_none());
    assert_eq!(store.load_plugin_state(SOURCE).unwrap(), Some(original));
    // 已确知未发布时，目标仍可由另一次经批准的迁移明确占用。
    store.initialize_plugin_state(TARGET, b"{}").unwrap();
}

#[test]
fn target_and_audit_commit_together_after_reopen_with_exact_activation_evidence() {
    let fixture = tempfile::tempdir().unwrap();
    let path = fixture.path().join("plugin-state.sqlite");
    let store = SqliteStore::open(&path).unwrap();
    let source = store.initialize_plugin_state(SOURCE, b"{}").unwrap();
    let digest = INTENT.command_digest().unwrap();
    let scope = command(&digest);
    assert_eq!(
        store.begin_plugin_admin(INTENT, || true).unwrap(),
        PluginAdminAdmission::New
    );
    store.begin_plugin_state_migration(scope).unwrap();
    let candidate = b"[1,2]";
    let candidate_sha = format!("{:x}", Sha256::digest(candidate));
    store
        .stage_plugin_state_migration(scope, candidate, &candidate_sha)
        .unwrap();
    drop(store);

    let store = SqliteStore::open(&path).unwrap();
    let db = Connection::open(path).unwrap();
    assert_eq!(
        store
            .latest_committed_plugin_state_migration_revision(TARGET.plugin_id)
            .unwrap(),
        None,
    );
    let response = result(SOURCE);
    assert!(store.commit_plugin_admin(INTENT, &response, 4).is_err());
    assert!(
        store
            .commit_plugin_admin_with_migration(INTENT, &response, 4, Some(&source.state_sha256))
            .is_err()
    );
    let wrong_source = PluginStatePin {
        package_sha256: TARGET_PACKAGE,
        ..SOURCE
    };
    assert!(
        store
            .commit_plugin_admin_with_migration(
                INTENT,
                &result(wrong_source),
                4,
                Some(&candidate_sha)
            )
            .is_err()
    );
    db.execute_batch(
        "CREATE TRIGGER fail_migration_audit BEFORE INSERT ON audit_records
         WHEN NEW.decision='completed' AND NEW.action='plugin.upgrade'
         BEGIN SELECT RAISE(ABORT, 'test'); END;",
    )
    .unwrap();
    assert!(
        store
            .commit_plugin_admin_with_migration(INTENT, &response, 4, Some(&candidate_sha))
            .is_err()
    );
    assert!(store.load_plugin_state(TARGET).unwrap().is_none());
    assert_eq!(
        store.begin_plugin_admin(INTENT, || false).unwrap(),
        PluginAdminAdmission::InDoubt
    );
    db.execute_batch("DROP TRIGGER fail_migration_audit")
        .unwrap();
    store
        .commit_plugin_admin_with_migration(INTENT, &response, 4, Some(&candidate_sha))
        .unwrap();
    store
        .commit_plugin_admin_with_migration(INTENT, &response, 4, Some(&candidate_sha))
        .unwrap();
    assert_eq!(
        store.begin_plugin_admin(INTENT, || false).unwrap(),
        PluginAdminAdmission::Replay(response)
    );
    let target = store.load_plugin_state(TARGET).unwrap().unwrap();
    assert_eq!(target.json, candidate);
    assert_eq!(target.state_sha256, candidate_sha);
    assert_eq!(store.load_plugin_state(SOURCE).unwrap(), Some(source));
    store
        .validate_plugin_state_rollback(TARGET, SOURCE)
        .unwrap();
    assert!(
        store
            .validate_plugin_state_rollback(TARGET, wrong_source)
            .is_err()
    );
    assert_eq!(
        store
            .verify_committed_plugin_state_migration(scope, 4, &candidate_sha)
            .unwrap(),
        target,
    );
    assert_eq!(
        store
            .latest_committed_plugin_state_migration_revision(TARGET.plugin_id)
            .unwrap(),
        Some(4),
    );
    assert_eq!(
        store
            .latest_committed_plugin_state_migration_revision("other.worker")
            .unwrap(),
        None,
    );
    // 历史回滚关系不能证明任意命令或另一个发布版本曾完成迁移。
    let forged = PluginStateMigration {
        command_digest: CONFIRMATION,
        ..scope
    };
    assert!(
        store
            .verify_committed_plugin_state_migration(forged, 4, &candidate_sha)
            .is_err()
    );
    assert!(
        store
            .verify_committed_plugin_state_migration(scope, 5, &candidate_sha)
            .is_err()
    );
    let wrong_revision = PluginStateMigration {
        expected_revision: 4,
        ..scope
    };
    assert!(
        store
            .verify_committed_plugin_state_migration(wrong_revision, 5, &candidate_sha)
            .is_err()
    );
    assert!(
        store
            .verify_committed_plugin_state_migration(scope, 4, SOURCE_SCHEMA)
            .is_err()
    );
    // 终态审计独立过期。保留的命令回执在启动时仍必须与该次选版完全对应。
    db.execute(
        "DELETE FROM audit_records WHERE action='plugin.upgrade'",
        [],
    )
    .unwrap();
    store
        .verify_committed_plugin_state_migration(scope, 4, &candidate_sha)
        .unwrap();
    db.execute(
        "UPDATE plugin_admin_intents SET receipt_json=json_set(receipt_json,'$.previous_package_sha256',?1)
         WHERE command_digest=?2",
        rusqlite::params![TARGET_PACKAGE, digest],
    ).unwrap();
    assert!(
        store
            .verify_committed_plugin_state_migration(scope, 4, &candidate_sha)
            .is_err()
    );
    db.execute(
        "UPDATE plugin_admin_intents SET resulting_revision='5' WHERE command_digest=?1",
        [digest],
    )
    .unwrap();
    assert!(
        store
            .latest_committed_plugin_state_migration_revision(TARGET.plugin_id)
            .is_err()
    );
}
