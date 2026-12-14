//! 在线插件变更先持久确认，再写入与选择版本绑定的发布回执。

use codeagent_plugin_session_management::storage::{
    PluginAdminAdmission, PluginAdminIntent, PluginAdminPublication, PluginAdminSelection,
    SqliteStore, StorageError,
};
use rusqlite::Connection;
use serde_json::json;

const PACKAGE: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const CONFIRMATION: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

fn command() -> PluginAdminIntent<'static> {
    PluginAdminIntent {
        action: "upgrade",
        plugin_id: "example.worker",
        target_version: "2.0.0",
        package_sha256: PACKAGE,
        expected_revision: 1,
        request_id: "admin-request",
        idempotency_key: "admin-key",
        confirmation_digest: CONFIRMATION,
        subject_id: "local-user",
        device_id: None,
    }
}

#[test]
fn unresolved_activation_remains_pending_even_when_its_confirmation_audit_is_missing() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("plugins.db");
    let store = SqliteStore::open(&path).unwrap();
    let input = command();
    assert!(store.has_pending_plugin_admin("").is_err());
    assert!(!store.has_pending_plugin_admin(input.plugin_id).unwrap());
    store.begin_plugin_admin(input, || true).unwrap();
    assert!(store.has_pending_plugin_admin(input.plugin_id).unwrap());
    assert!(!store.has_pending_plugin_admin("unrelated.plugin").unwrap());
    store.reject_plugin_admin(input, "unavailable").unwrap();
    assert!(!store.has_pending_plugin_admin(input.plugin_id).unwrap());

    let completed = PluginAdminIntent {
        idempotency_key: "successful-plugin-key",
        ..input
    };
    store.begin_plugin_admin(completed, || true).unwrap();
    store
        .commit_plugin_admin(completed, &result(2, Some(("2.0.0", PACKAGE))), 2)
        .unwrap();
    assert!(!store.has_pending_plugin_admin(input.plugin_id).unwrap());

    let next = PluginAdminIntent {
        idempotency_key: "next-plugin-key",
        ..input
    };
    store.begin_plugin_admin(next, || true).unwrap();
    let raw = Connection::open(&path).unwrap();
    raw.execute("DELETE FROM audit_records WHERE decision='confirmed'", [])
        .unwrap();
    assert!(store.pending_plugin_admins("").unwrap().is_empty());
    assert!(store.has_pending_plugin_admin(input.plugin_id).unwrap());
}

#[test]
fn authenticated_device_identity_is_durable_and_cannot_be_swapped_on_retry() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("plugins.db");
    let store = SqliteStore::open(&path).unwrap();
    let input = PluginAdminIntent {
        subject_id: "workspace-owner",
        device_id: Some("verified-device"),
        ..command()
    };
    assert_eq!(
        store.begin_plugin_admin(input, || true).unwrap(),
        PluginAdminAdmission::New
    );
    store
        .commit_plugin_admin(input, &result(2, Some(("2.0.0", PACKAGE))), 2)
        .unwrap();
    drop(store);

    let store = SqliteStore::open(&path).unwrap();
    for altered in [
        PluginAdminIntent {
            device_id: Some("wrong-device"),
            ..input
        },
        PluginAdminIntent {
            subject_id: "wrong-owner",
            ..input
        },
        PluginAdminIntent {
            subject_id: "launcher",
            device_id: None,
            ..input
        },
    ] {
        assert!(matches!(
            store.begin_plugin_admin(altered, || false),
            Err(StorageError::DuplicateIdempotency)
        ));
    }
    let PluginAdminAdmission::Replay(report) = store.begin_plugin_admin(input, || false).unwrap()
    else {
        panic!("original device could not replay its receipt");
    };
    assert!(!report.contains("verified-device"));
    let raw = Connection::open(&path).unwrap();
    let matched: i64 = raw
        .query_row(
            "SELECT count(*) FROM audit_records WHERE action='plugin.upgrade'
         AND subject_id='workspace-owner' AND device_id='verified-device'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(matched, 2);
}

#[test]
fn restart_recovers_only_the_exact_publication_or_unchanged_confirmed_revision() {
    let directory = tempfile::tempdir().unwrap();
    let database = directory.path().join("plugins.db");
    let store = SqliteStore::open(&database).unwrap();
    let input = command();
    assert_eq!(
        store.begin_plugin_admin(input, || true).unwrap(),
        PluginAdminAdmission::New
    );
    let digest = input.command_digest().unwrap();
    drop(store);

    let store = SqliteStore::open(&database).unwrap();
    let pending = store.pending_plugin_admins("").unwrap();
    assert_eq!(pending.len(), 1);
    let after = PluginAdminSelection {
        revision: 2,
        active: Some(("2.0.0", PACKAGE)),
        previous: None,
    };
    let automatic = PluginAdminSelection {
        revision: 3,
        active: None,
        previous: after.active,
    };
    let wrong = PluginAdminPublication {
        command_digest: CONFIRMATION,
        selection: after,
    };
    assert!(
        !store
            .reconcile_plugin_admin(&pending[0], automatic, Some(wrong))
            .unwrap()
    );
    assert!(
        !store
            .reconcile_plugin_admin(&pending[0], after, None)
            .unwrap()
    );
    let exact = PluginAdminPublication {
        command_digest: &digest,
        selection: after,
    };
    assert!(
        store
            .reconcile_plugin_admin(&pending[0], automatic, Some(exact))
            .unwrap()
    );
    let PluginAdminAdmission::Replay(encoded) = store.begin_plugin_admin(input, || false).unwrap()
    else {
        panic!("recovered receipt not found");
    };
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&encoded).unwrap()["revision"],
        2
    );
    assert!(store.pending_plugin_admins("").unwrap().is_empty());

    let second = PluginAdminIntent {
        idempotency_key: "next-command",
        expected_revision: 3,
        ..input
    };
    assert_eq!(
        store.begin_plugin_admin(second, || true).unwrap(),
        PluginAdminAdmission::New
    );
    let pending = store.pending_plugin_admins("").unwrap();
    assert!(
        store
            .reconcile_plugin_admin(&pending[0], automatic, Some(exact))
            .unwrap()
    );
    assert_eq!(
        store.begin_plugin_admin(second, || false).unwrap(),
        PluginAdminAdmission::Rejected("unavailable".into())
    );
}

fn result(revision: u64, active: Option<(&str, &str)>) -> String {
    json!({
        "state": "applied",
        "action": if active.is_some() { "upgrade" } else { "disable" },
        "target_version": "2.0.0",
        "package_sha256": PACKAGE,
        "plugin_id": "example.worker",
        "revision": revision,
        "active_version": active.map(|(version, _)| version),
        "active_package_sha256": active.map(|(_, digest)| digest),
        "previous_version": active.is_none().then_some("2.0.0"),
        "previous_package_sha256": active.is_none().then_some(PACKAGE),
    })
    .to_string()
}

#[test]
fn a_proven_rejection_replays_the_failure_without_blocking_a_different_command() {
    let directory = tempfile::tempdir().unwrap();
    let database = directory.path().join("plugins.db");
    let store = SqliteStore::open(&database).unwrap();
    let input = command();
    assert!(store.reject_plugin_admin(input, "unavailable").is_err());
    store.begin_plugin_admin(input, || true).unwrap();
    assert!(
        store
            .reject_plugin_admin(input, "untrusted message")
            .is_err()
    );
    assert!(
        store
            .reject_plugin_admin(
                PluginAdminIntent {
                    expected_revision: 0,
                    ..input
                },
                "unavailable"
            )
            .is_err()
    );
    let raw = Connection::open(&database).unwrap();
    raw.execute(
        "UPDATE audit_records SET retention_until = '2000-01-01T00:00:00Z'",
        [],
    )
    .unwrap();
    // 待对账的确认审计在普通留存期结束后仍可验证。
    assert_eq!(store.prune_expired_audit_records().unwrap(), 0);
    store.reject_plugin_admin(input, "unavailable").unwrap();
    assert_eq!(store.prune_expired_audit_records().unwrap(), 1);
    drop(store);

    let store = SqliteStore::open(&database).unwrap();
    assert_eq!(
        store.begin_plugin_admin(input, || false).unwrap(),
        PluginAdminAdmission::Rejected("unavailable".into())
    );
    assert!(store.reject_plugin_admin(input, "conflict").is_err());
    assert!(
        store
            .commit_plugin_admin(input, &result(2, Some(("2.0.0", PACKAGE))), 2)
            .is_err()
    );
    assert_eq!(
        store
            .begin_plugin_admin(
                PluginAdminIntent {
                    idempotency_key: "after-rejection",
                    ..input
                },
                || true
            )
            .unwrap(),
        PluginAdminAdmission::New
    );
}

#[test]
fn confirmation_is_durable_before_selection_and_retry_cannot_apply_twice() {
    let directory = tempfile::tempdir().unwrap();
    let database = directory.path().join("plugins.db");
    let connected = Connection::open(&database).unwrap();
    let store = SqliteStore::open(&database).unwrap();
    let input = command();
    let output = result(2, Some(("2.0.0", PACKAGE)));

    assert_eq!(
        store.begin_plugin_admin(input, || false).unwrap(),
        PluginAdminAdmission::ConfirmationRequired
    );
    assert!(
        !store
            .has_plugin_admin_intent(input.idempotency_key)
            .unwrap()
    );
    assert!(store.commit_plugin_admin(input, &output, 2).is_err());
    assert_eq!(
        store.begin_plugin_admin(input, || true).unwrap(),
        PluginAdminAdmission::New
    );
    assert!(
        store
            .has_plugin_admin_intent(input.idempotency_key)
            .unwrap()
    );
    let before: (String, String) = connected.query_row(
        "SELECT subject_id, decision FROM audit_records WHERE action='plugin.upgrade' AND resource='example.worker'",
        [], |row| Ok((row.get(0)?, row.get(1)?)),
    ).unwrap();
    assert_eq!(before, ("local-user".into(), "confirmed".into()));
    drop(store);

    let store = SqliteStore::open(&database).unwrap();
    assert_eq!(
        store.begin_plugin_admin(input, || false).unwrap(),
        PluginAdminAdmission::InDoubt
    );
    assert_eq!(
        store
            .begin_plugin_admin(
                PluginAdminIntent {
                    idempotency_key: "new-key",
                    ..input
                },
                || true
            )
            .unwrap(),
        PluginAdminAdmission::InDoubt
    );
    assert!(matches!(
        store.begin_plugin_admin(
            PluginAdminIntent {
                action: "rollback",
                ..input
            },
            || true
        ),
        Err(StorageError::DuplicateIdempotency)
    ));
    assert!(matches!(
        store.begin_plugin_admin(
            PluginAdminIntent {
                confirmation_digest: PACKAGE,
                ..input
            },
            || false
        ),
        Err(StorageError::DuplicateIdempotency)
    ));
    assert!(store.commit_plugin_admin(input, &output, 3).is_err());
    assert!(
        store
            .commit_plugin_admin(input, &result(2, Some(("3.0.0", PACKAGE))), 2)
            .is_err()
    );
    store.commit_plugin_admin(input, &output, 2).unwrap();
    store.commit_plugin_admin(input, &output, 2).unwrap();
    drop(store);

    let store = SqliteStore::open(&database).unwrap();
    assert_eq!(
        store.begin_plugin_admin(input, || false).unwrap(),
        PluginAdminAdmission::Replay(output)
    );
    let count: i64 = connected.query_row(
        "SELECT COUNT(*) FROM audit_records WHERE action='plugin.upgrade' AND resource='example.worker'",
        [], |row| row.get(0),
    ).unwrap();
    assert_eq!(count, 2);
}

#[test]
fn audit_failure_rolls_back_both_the_confirmation_and_completion_transitions() {
    let directory = tempfile::tempdir().unwrap();
    let database = directory.path().join("plugins.db");
    let store = SqliteStore::open(&database).unwrap();
    let connected = Connection::open(&database).unwrap();
    let input = PluginAdminIntent {
        action: "disable",
        ..command()
    };
    let output = result(2, None);
    connected
        .execute_batch(
            "CREATE TRIGGER refuse_plugin_audit BEFORE INSERT ON audit_records
         WHEN NEW.action='plugin.disable'
         BEGIN SELECT RAISE(IGNORE); END;",
        )
        .unwrap();
    assert!(store.begin_plugin_admin(input, || true).is_err());
    assert!(
        !store
            .has_plugin_admin_intent(input.idempotency_key)
            .unwrap()
    );
    connected
        .execute_batch("DROP TRIGGER refuse_plugin_audit;")
        .unwrap();
    assert_eq!(
        store.begin_plugin_admin(input, || true).unwrap(),
        PluginAdminAdmission::New
    );
    connected
        .execute_batch(
            "CREATE TRIGGER refuse_plugin_audit BEFORE INSERT ON audit_records
         WHEN NEW.action='plugin.disable' AND NEW.decision='completed'
         BEGIN SELECT RAISE(ABORT, 'test audit unavailable'); END;",
        )
        .unwrap();
    assert!(store.commit_plugin_admin(input, &output, 2).is_err());
    assert_eq!(
        store.begin_plugin_admin(input, || false).unwrap(),
        PluginAdminAdmission::InDoubt
    );
    connected
        .execute_batch("DROP TRIGGER refuse_plugin_audit;")
        .unwrap();
    store.commit_plugin_admin(input, &output, 2).unwrap();
    assert_eq!(
        store.begin_plugin_admin(input, || false).unwrap(),
        PluginAdminAdmission::Replay(output)
    );
}
