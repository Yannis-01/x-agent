//! 通过生产 SQLite 入口验证 Profile 发布、审计、幂等和新会话、Turn 的固定语义。

use codeagent_plugin_configuration_and_feature_flags::{ConfigManager, Profile, UpdatePolicy};
use codeagent_plugin_session_management::storage::{
    MessageTurnAdmission, ProfileSnapshotOperation, ProfileSnapshotWrite, SessionCreate,
    SqliteStore, StorageError, TurnVersion,
};
use rusqlite::Connection;

const BOOT: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const CHANGE: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const ROLLBACK: &str = "cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc";
const SOURCE: &str = "dddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddd";
const UPDATE_SOURCE: &str = "eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee";
const NOW: &str = "2026-11-23T00:00:00Z";

fn initialize(profile: &Profile) -> ProfileSnapshotWrite<'_> {
    ProfileSnapshotWrite {
        operation: ProfileSnapshotOperation::Initialize,
        expected_revision: 0,
        profile,
        source_digest: SOURCE,
        command_digest: BOOT,
        request_id: "bootstrap",
        idempotency_key: "bootstrap-idempotency",
        subject_id: "local-service",
        device_id: None,
        fields: &[],
    }
}

#[test]
fn session_retention_is_fixed_from_the_profile_committed_at_creation() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("profiles.sqlite");
    let store = SqliteStore::open(&path).unwrap();
    store.create_legacy_local_session("default").unwrap();

    let mut manager = ConfigManager::new();
    let configured = manager
        .apply(
            "startup",
            "session: { retention_days: 30 }",
            UpdatePolicy::FiberUpdate,
        )
        .unwrap();
    store
        .commit_profile_snapshot(initialize(&configured.snapshot.profile))
        .unwrap();
    let request = || SessionCreate {
        session_id: "configured",
        request_id: "create-request",
        idempotency_key: "create-idempotency",
        workspace_id: "workspace-local",
        title: "Profile retention",
        config_profile: "default",
    };
    store.create_local_session(request()).unwrap();

    let changed = manager
        .apply(
            "startup",
            "session: { retention_days: 12 }",
            UpdatePolicy::FiberUpdate,
        )
        .unwrap();
    store
        .commit_profile_snapshot(ProfileSnapshotWrite {
            operation: ProfileSnapshotOperation::Rebase,
            expected_revision: 1,
            source_digest: UPDATE_SOURCE,
            command_digest: CHANGE,
            request_id: "startup-rebase",
            idempotency_key: "startup-rebase-idempotency",
            fields: &changed.fields,
            ..initialize(&changed.snapshot.profile)
        })
        .unwrap();
    drop(store);

    let store = SqliteStore::open(&path).unwrap();
    store.create_local_session(request()).unwrap();
    store.create_legacy_local_session("rebased").unwrap();
    let db = Connection::open(&path).unwrap();
    for (id, expected_days) in [("default", 90), ("configured", 30), ("rebased", 12)] {
        let actual_seconds: i64 = db
            .query_row(
                "SELECT unixepoch(retention_until) - unixepoch(created_at)
                 FROM sessions WHERE session_id=?1",
                [id],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(actual_seconds, expected_days * 86_400, "{id}");
    }
}

#[test]
fn historical_profile_with_unrepresentable_retention_cannot_partially_create_a_session() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("profiles.sqlite");
    let store = SqliteStore::open(&path).unwrap();
    let mut previous = Profile::default();
    previous.session.retention_days = u32::MAX;
    store
        .commit_profile_snapshot(initialize(&previous))
        .unwrap();
    let error = store.create_legacy_local_session("invalid").unwrap_err();
    assert!(matches!(
        error,
        StorageError::Conflict(ref detail) if detail.contains("retention_until")
    ));
    let db = Connection::open(&path).unwrap();
    let created: bool = db
        .query_row("SELECT EXISTS(SELECT 1 FROM workspaces)", [], |row| {
            row.get(0)
        })
        .unwrap();
    assert!(!created);
}

#[test]
fn publishes_complete_snapshots_and_replays_older_receipts_after_rollback_and_restart() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("profiles.sqlite");
    let store = SqliteStore::open(&path).unwrap();
    let mut manager = ConfigManager::new();
    let baseline = manager.current();
    let original = store
        .commit_profile_snapshot(initialize(&baseline.profile))
        .unwrap()
        .snapshot;
    assert_eq!(original.revision, baseline.revision);
    let change = manager
        .apply(
            "operator",
            "rate_limit: { token_bucket_capacity: 12 }",
            UpdatePolicy::HotUpdate,
        )
        .unwrap();
    let apply = ProfileSnapshotWrite {
        operation: ProfileSnapshotOperation::Apply,
        expected_revision: 1,
        profile: &change.snapshot.profile,
        source_digest: UPDATE_SOURCE,
        command_digest: CHANGE,
        request_id: "apply",
        idempotency_key: "apply-idempotency",
        subject_id: "local-user",
        device_id: Some("tui"),
        fields: &change.fields,
    };
    let second = store.commit_profile_snapshot(apply).unwrap().snapshot;
    assert_eq!(
        second.previous_id.as_deref(),
        Some(original.snapshot_id.as_str())
    );
    assert!(store.commit_profile_snapshot(apply).unwrap().replayed);
    assert!(matches!(
        store.commit_profile_snapshot(ProfileSnapshotWrite {
            idempotency_key: "stale-command",
            ..apply
        }),
        Err(StorageError::Conflict(_))
    ));

    let rollback = manager.rollback(UpdatePolicy::HotUpdate).unwrap();
    let restore = ProfileSnapshotWrite {
        operation: ProfileSnapshotOperation::Rollback {
            snapshot_id: &original.snapshot_id,
        },
        expected_revision: 2,
        profile: &rollback.snapshot.profile,
        source_digest: SOURCE,
        command_digest: ROLLBACK,
        request_id: "rollback",
        idempotency_key: "rollback-idempotency",
        fields: &rollback.fields,
        ..apply
    };
    assert!(
        store
            .commit_profile_snapshot(ProfileSnapshotWrite {
                source_digest: UPDATE_SOURCE,
                ..restore
            })
            .is_err()
    );
    let third = store.commit_profile_snapshot(restore).unwrap().snapshot;
    assert_eq!(third.effective_json, original.effective_json);
    assert_ne!(third.snapshot_id, original.snapshot_id);
    assert_eq!(
        third.previous_id.as_deref(),
        Some(second.snapshot_id.as_str())
    );
    drop(store);

    let reopened = SqliteStore::open(&path).unwrap();
    assert_eq!(reopened.active_profile_snapshot().unwrap(), Some(third));
    assert_eq!(
        reopened
            .replay_profile_snapshot(apply.idempotency_key, CHANGE, "local-user", Some("tui"))
            .unwrap(),
        Some(second)
    );
    assert!(matches!(
        reopened.replay_profile_snapshot(
            apply.idempotency_key,
            CHANGE,
            "local-user",
            Some("other")
        ),
        Err(StorageError::DuplicateIdempotency)
    ));
    assert!(matches!(
        reopened.replay_profile_snapshot(apply.idempotency_key, BOOT, "local-user", Some("tui")),
        Err(StorageError::DuplicateIdempotency)
    ));
    assert_eq!(
        reopened.profile_hot_override_paths().unwrap(),
        ["rate_limit.token_bucket_capacity"]
    );
    assert_eq!(
        reopened.profile_snapshot(&original.snapshot_id).unwrap(),
        Some(original)
    );
}

#[test]
fn profile_publication_and_field_audit_share_a_transaction_and_pin_admission() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("profiles.sqlite");
    let store = SqliteStore::open(&path).unwrap();
    let db = Connection::open(&path).unwrap();
    store.create_legacy_local_session("legacy").unwrap();
    save_turn(&store, "legacy-turn", "legacy", "branch-legacy");
    assert!(
        store
            .turn_profile_snapshot("legacy-turn")
            .unwrap()
            .is_none()
    );
    let mut manager = ConfigManager::new();
    let baseline = manager.current();
    let initial = store
        .commit_profile_snapshot(initialize(&baseline.profile))
        .unwrap()
        .snapshot;
    store.create_legacy_local_session("original").unwrap();
    save_turn(&store, "earlier", "original", "branch-original");
    let change = manager
        .apply(
            "operator",
            "rate_limit: { token_bucket_capacity: 12, token_bucket_refill_per_second: 4 }",
            UpdatePolicy::HotUpdate,
        )
        .unwrap();
    let apply = ProfileSnapshotWrite {
        operation: ProfileSnapshotOperation::Apply,
        expected_revision: 1,
        profile: &change.snapshot.profile,
        source_digest: UPDATE_SOURCE,
        command_digest: CHANGE,
        request_id: "change",
        idempotency_key: "change-idempotency",
        subject_id: "local-user",
        device_id: None,
        fields: &change.fields,
    };
    assert!(
        store
            .commit_profile_snapshot(ProfileSnapshotWrite {
                fields: &change.fields[..1],
                ..apply
            })
            .is_err()
    );
    db.execute_batch(
        "CREATE TRIGGER fail_profile_audit BEFORE INSERT ON audit_records WHEN NEW.action='profile.apply'
         BEGIN SELECT RAISE(ABORT,'injected'); END;",
    ).unwrap();
    assert!(store.commit_profile_snapshot(apply).is_err());
    assert_eq!(
        store.active_profile_snapshot().unwrap(),
        Some(initial.clone())
    );
    let snapshots: i64 = db
        .query_row("SELECT count(*) FROM config_snapshots", [], |row| {
            row.get(0)
        })
        .unwrap();
    assert_eq!(snapshots, 1);
    db.execute_batch("DROP TRIGGER fail_profile_audit").unwrap();
    let newer = store.commit_profile_snapshot(apply).unwrap().snapshot;
    store.create_legacy_local_session("new").unwrap();
    save_turn(&store, "later", "original", "branch-original");
    for (id, expected, query) in [
        (
            "earlier",
            &initial.snapshot_id,
            "SELECT config_snapshot_id FROM turns WHERE turn_id=?1",
        ),
        (
            "later",
            &newer.snapshot_id,
            "SELECT config_snapshot_id FROM turns WHERE turn_id=?1",
        ),
        (
            "original",
            &initial.snapshot_id,
            "SELECT config_snapshot_id FROM sessions WHERE session_id=?1",
        ),
        (
            "new",
            &newer.snapshot_id,
            "SELECT config_snapshot_id FROM sessions WHERE session_id=?1",
        ),
    ] {
        let actual: String = db.query_row(query, [id], |row| row.get(0)).unwrap();
        assert_eq!(&actual, expected);
    }
    assert_eq!(
        store.turn_profile_snapshot("earlier").unwrap(),
        Some(initial)
    );
    assert_eq!(store.turn_profile_snapshot("later").unwrap(), Some(newer));
    let (change_details, audit): (String, String) = db.query_row(
        "SELECT r.changes_json, a.details_digest FROM service_profile_revisions r
         JOIN audit_records a ON a.resource=r.snapshot_id WHERE r.revision=2 AND a.action='profile.apply'",
        [],
        |row| Ok((row.get(0)?, row.get(1)?)),
    ).unwrap();
    assert_eq!(audit.len(), 64);
    assert!(change_details.contains("rate_limit.token_bucket_capacity"));
    assert!(!change_details.contains("change-idempotency"));
    assert!(!change_details.contains("token_bucket_capacity\":12"));
}

#[test]
fn concurrent_publishers_share_one_expected_revision_and_rebase_is_service_only() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("profiles.sqlite");
    let first = SqliteStore::open(&path).unwrap();
    let second = SqliteStore::open(&path).unwrap();
    let defaults = Profile::default();
    first
        .commit_profile_snapshot(initialize(&defaults))
        .unwrap();
    assert!(first.profile_hot_override_paths().unwrap().is_empty());
    let gate = std::sync::Barrier::new(2);
    let publish = |store: &SqliteStore, change: &str, key: &str, digest: &str| {
        let mut manager = ConfigManager::new();
        let snapshot = manager
            .apply("operator", change, UpdatePolicy::HotUpdate)
            .unwrap();
        gate.wait();
        store.commit_profile_snapshot(ProfileSnapshotWrite {
            operation: ProfileSnapshotOperation::Apply,
            expected_revision: 1,
            profile: &snapshot.snapshot.profile,
            source_digest: SOURCE,
            command_digest: digest,
            request_id: key,
            idempotency_key: key,
            subject_id: "local-user",
            device_id: None,
            fields: &snapshot.fields,
        })
    };
    std::thread::scope(|threads| {
        let a = threads.spawn(|| {
            publish(
                &first,
                "rate_limit: { token_bucket_capacity: 12 }",
                "a",
                CHANGE,
            )
        });
        let b = threads.spawn(|| {
            publish(
                &second,
                "rate_limit: { token_bucket_capacity: 11 }",
                "b",
                ROLLBACK,
            )
        });
        let results = [a.join().unwrap(), b.join().unwrap()];
        assert_eq!(results.into_iter().filter(Result::is_ok).count(), 1);
    });
    let current = first.active_profile_snapshot().unwrap().unwrap();
    let profile: Profile = serde_json::from_str(&current.effective_json).unwrap();
    let mut manager = ConfigManager::new();
    let hot_settings = format!(
        "rate_limit: {{ token_bucket_capacity: {} }}",
        profile.rate_limit.token_bucket_capacity
    );
    manager
        .apply("hot", &hot_settings, UpdatePolicy::HotUpdate)
        .unwrap();
    let change = manager
        .apply(
            "startup",
            "backup: { retention_days: 28 }\nruntime: { plugin_health: { cooldown_seconds: 61 } }",
            UpdatePolicy::FiberUpdate,
        )
        .unwrap();
    let rebase = ProfileSnapshotWrite {
        operation: ProfileSnapshotOperation::Rebase,
        expected_revision: current.revision,
        profile: &change.snapshot.profile,
        source_digest: UPDATE_SOURCE,
        command_digest: BOOT,
        request_id: "rebase",
        idempotency_key: "rebase-id",
        subject_id: "local-service",
        device_id: None,
        fields: &change.fields,
    };
    assert!(
        first
            .commit_profile_snapshot(ProfileSnapshotWrite {
                subject_id: "local-user",
                ..rebase
            })
            .is_err()
    );
    assert!(
        first
            .commit_profile_snapshot(ProfileSnapshotWrite {
                device_id: Some("cli"),
                ..rebase
            })
            .is_err()
    );
    let rebased = first.commit_profile_snapshot(rebase).unwrap().snapshot;
    assert_eq!(rebased.revision, 3);
    assert_eq!(
        rebased.previous_id.as_deref(),
        Some(current.snapshot_id.as_str())
    );
    assert_eq!(
        first.profile_snapshot(&current.snapshot_id).unwrap(),
        Some(current)
    );
    assert_eq!(
        first.profile_hot_override_paths().unwrap(),
        ["rate_limit.token_bucket_capacity"]
    );
}

fn save_turn(store: &SqliteStore, turn: &str, session: &str, branch: &str) {
    store
        .admit_local_turn(
            MessageTurnAdmission {
                turn_id: turn,
                session_id: session,
                branch_id: branch,
                input_message_id: &format!("message-{turn}"),
                config_snapshot_id: "config-default",
                plugin_versions_json: "{}",
                secret_reference_versions_json: "{}",
                budget_snapshot_json: "{}",
                queue_entry_id: &format!("queue-{turn}"),
                request_id: turn,
                idempotency_key: turn,
                input_reference: turn,
                role: "user",
                content_json: Some(r#""input""#),
                content_digest: SOURCE,
                now: NOW,
            },
            TurnVersion {
                state: "Admitted",
                version: 1,
            },
            "[]",
            None,
        )
        .unwrap();
}
