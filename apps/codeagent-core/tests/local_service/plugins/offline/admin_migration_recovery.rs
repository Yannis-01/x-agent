//! 在不同掉电点留下 SQLite 与活动选择，再通过真实服务启动对账。

use super::*;
use codeagent_plugin_extension_management::{
    HostCompatibility, PluginActivationMigration, PluginInstallationStore, PluginPackagePin,
};
use codeagent_plugin_session_management::storage::{
    PluginAdminAdmission, PluginAdminIntent, PluginStateMigration, PluginStatePin, SqliteStore,
};
use rusqlite::Connection;

const ID: &str = "example.offline";
const SOURCE: &[u8] = br#"{"value":1}"#;
const MIGRATED: &[u8] = br#"{"value":2}"#;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum CrashPoint {
    BeforeSelection,
    AfterSelection,
    MissingStagedState,
    WrongStagedDigest,
    InvalidCandidateShape,
    InvalidSourceShape,
    WrongTargetSchemaDigest,
    AuditCommitFailure,
}

#[tokio::test]
async fn plugin_state_migration_recovery_requires_both_selection_and_exact_staged_state() {
    for crash in [
        CrashPoint::BeforeSelection,
        CrashPoint::AfterSelection,
        CrashPoint::MissingStagedState,
        CrashPoint::WrongStagedDigest,
        CrashPoint::InvalidCandidateShape,
        CrashPoint::InvalidSourceShape,
        CrashPoint::WrongTargetSchemaDigest,
        CrashPoint::AuditCommitFailure,
    ] {
        exercise(crash).await;
    }
}

async fn exercise(crash: CrashPoint) {
    let directory = tempfile::tempdir().unwrap();
    let data = directory.path();
    let key = SigningKey::from_bytes(&[47; 32]);
    let mut trust = TrustedKeyRing::default();
    trust
        .insert(KEY_ID, key.verifying_key().to_bytes())
        .unwrap();
    let old = install(data, "1.2.3", "supported", &trust, &key);
    let new = install(data, "2.0.0", "required", &trust, &key);
    let inventory =
        PluginInstallationStore::open(data.join("plugins"), HostCompatibility::default()).unwrap();
    let selected = inventory.initialize_activation(ID, &old, &trust).unwrap();
    fs::create_dir_all(data.join("db")).unwrap();
    let database = data.join("db/codeagent.sqlite");
    let store = SqliteStore::open(&database).unwrap();
    let token_hash = "f".repeat(64);
    let command = PluginAdminIntent {
        action: "upgrade",
        plugin_id: ID,
        target_version: &new.version,
        package_sha256: &new.package_sha256,
        expected_revision: 0,
        request_id: "stateful-upgrade",
        idempotency_key: "stateful-upgrade-key",
        confirmation_digest: &token_hash,
        subject_id: "launcher",
        device_id: None,
    };
    assert_eq!(
        store.begin_plugin_admin(command, || true).unwrap(),
        PluginAdminAdmission::New
    );
    let command_hash = command.command_digest().unwrap();
    let schema_hash = hex::encode(Sha256::digest(STATE_SCHEMA));
    let unusable_schema = "e".repeat(64);
    let target_schema = if crash == CrashPoint::WrongTargetSchemaDigest {
        &unusable_schema
    } else {
        &schema_hash
    };
    let scope = PluginStateMigration {
        command_digest: &command_hash,
        source: state_pin(&old, &schema_hash),
        target: state_pin(&new, target_schema),
        expected_revision: 0,
    };
    let candidate = if crash == CrashPoint::InvalidCandidateShape {
        br#"{"value":"wrong-type"}"#.as_slice()
    } else {
        MIGRATED
    };
    let state_digest = hex::encode(Sha256::digest(candidate));
    let source = if crash == CrashPoint::InvalidSourceShape {
        br#"{"value":"invalid-old-state"}"#.as_slice()
    } else {
        SOURCE
    };
    store.initialize_plugin_state(scope.source, source).unwrap();
    if crash != CrashPoint::MissingStagedState {
        store.begin_plugin_state_migration(scope).unwrap();
        store
            .stage_plugin_state_migration(scope, candidate, &state_digest)
            .unwrap();
    }
    assert!(store.load_plugin_state(scope.target).unwrap().is_none());
    if crash != CrashPoint::BeforeSelection {
        let observed = if crash == CrashPoint::WrongStagedDigest {
            "b".repeat(64)
        } else {
            state_digest.clone()
        };
        inventory
            .publish_activation_with_migration(
                ID,
                Some(&selected),
                None,
                &new,
                &trust,
                PluginActivationMigration {
                    command_digest: &command_hash,
                    state_sha256: &observed,
                },
            )
            .unwrap();
    }
    let expected_selection = inventory.activation(ID).unwrap();
    drop(store);
    let raw = Connection::open(&database).unwrap();
    if crash == CrashPoint::AuditCommitFailure {
        raw.execute_batch(
            "CREATE TRIGGER fail_publish_audit BEFORE INSERT ON audit_records
            WHEN NEW.action='plugin.upgrade' AND NEW.decision='completed'
            BEGIN SELECT RAISE(ABORT, 'synthetic audit failure'); END;",
        )
        .unwrap();
    }
    start(data, &trust).await;
    let store = SqliteStore::open(&database).unwrap();
    let receipt = store.begin_plugin_admin(command, || false).unwrap();
    match crash {
        CrashPoint::BeforeSelection => assert_eq!(
            receipt,
            PluginAdminAdmission::Rejected("unavailable".into())
        ),
        CrashPoint::AfterSelection => assert!(matches!(receipt, PluginAdminAdmission::Replay(_))),
        _ => assert_eq!(receipt, PluginAdminAdmission::InDoubt, "{crash:?}"),
    }
    assert_eq!(
        store.load_plugin_state(scope.source).unwrap().unwrap().json,
        source
    );
    let loaded = store.load_plugin_state(scope.target).unwrap();
    assert_eq!(
        loaded.as_ref().map(|state| state.json.as_slice()),
        (crash == CrashPoint::AfterSelection).then_some(MIGRATED)
    );
    assert_eq!(inventory.activation(ID).unwrap(), expected_selection);
    let count: u32 = raw.query_row(
        "SELECT count(*) FROM audit_records WHERE action='plugin.upgrade' AND decision='completed'",
        [], |row| row.get(0)
    ).unwrap();
    assert_eq!(
        count,
        if crash == CrashPoint::AfterSelection {
            1
        } else {
            0
        }
    );
    if crash == CrashPoint::BeforeSelection {
        let discarded: bool = raw
            .query_row(
                "SELECT phase='Aborted' AND candidate_state_json IS NULL
             FROM plugin_state_migrations WHERE command_digest=?1",
                [&command_hash],
                |row| row.get(0),
            )
            .unwrap();
        assert!(discarded);
    }
    if crash == CrashPoint::AuditCommitFailure {
        drop(store);
        raw.execute_batch("DROP TRIGGER fail_publish_audit")
            .unwrap();
        start(data, &trust).await;
        let store = SqliteStore::open(&database).unwrap();
        assert!(matches!(
            store.begin_plugin_admin(command, || false).unwrap(),
            PluginAdminAdmission::Replay(_)
        ));
        assert_eq!(
            store.load_plugin_state(scope.target).unwrap().unwrap().json,
            MIGRATED
        );
        let count: u32 = raw.query_row(
            "SELECT count(*) FROM audit_records WHERE action='plugin.upgrade' AND decision='completed'",
            [], |row| row.get(0)
        ).unwrap();
        assert_eq!(count, 1);
    }
}

fn state_pin<'a>(pin: &'a PluginPackagePin, schema_sha256: &'a str) -> PluginStatePin<'a> {
    PluginStatePin {
        plugin_id: ID,
        plugin_version: &pin.version,
        package_sha256: &pin.package_sha256,
        schema_sha256,
    }
}

async fn start(data: &Path, trust: &TrustedKeyRing) {
    LocalService::open_with_installed_plugins(
        data,
        loopback(),
        TOKEN,
        &codeagent_plugin_configuration_and_feature_flags::Profile::default(),
        trust.clone(),
    )
    .await
    .unwrap()
    .serve_until(async {})
    .await
    .unwrap();
}

fn install(
    data: &Path,
    version: &str,
    migration: &str,
    trust: &TrustedKeyRing,
    key: &SigningKey,
) -> PluginPackagePin {
    let package = data.join(format!("migration-{version}.zip"));
    write_signed_version_with_migration(
        &package,
        version.as_bytes(),
        key,
        version,
        "allowlisted",
        migration,
    );
    let receipt = install_local_plugin(data, &package, trust).unwrap().receipt;
    PluginPackagePin {
        version: receipt.version,
        package_sha256: receipt.package_sha256,
    }
}
