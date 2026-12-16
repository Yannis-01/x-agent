use super::*;

#[tokio::test]
async fn an_admitted_recovery_tick_keeps_the_background_gate_busy_until_it_finishes() {
    let dir = tempfile::tempdir().unwrap();
    let sqlite = SqliteStore::open(dir.path().join("primary.sqlite")).unwrap();
    let (_drain, drain) = watch::channel(false);
    let (_storage, storage) = watch::channel(false);
    let gate = WorkerRecoveryGate {
        mutation: PluginAdminMutation::default(),
        drain,
        storage,
        sqlite,
    };
    let background = DetachedWrites::default();
    let running = gate.admit_tick(&background).unwrap();
    background.pause();
    assert!(gate.admit_tick(&background).is_none());

    let idle = background.wait_for_idle();
    tokio::pin!(idle);
    assert!(futures_util::poll!(&mut idle).is_pending());
    drop(running);
    idle.await;
    background.resume();
    assert!(gate.admit_tick(&background).is_some());
}

#[test]
fn latched_primary_fault_closes_recovery_before_the_status_signal_is_forwarded() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("primary.sqlite");
    let sqlite = SqliteStore::open(&path).unwrap().with_runtime_health();
    let (_drain, drain) = watch::channel(false);
    let (_storage, storage) = watch::channel(false);
    let gate = WorkerRecoveryGate {
        mutation: PluginAdminMutation::default(),
        drain,
        storage,
        sqlite: sqlite.clone(),
    };
    assert!(gate.permit().is_some());
    rusqlite::Connection::open(path)
        .unwrap()
        .execute_batch("DROP INDEX idx_turns_session_state")
        .unwrap();
    assert!(sqlite.check_runtime_schema().is_err());
    assert!(sqlite.runtime_fault().is_some());
    assert!(!*gate.storage.borrow());
    assert!(gate.closed());
    assert!(gate.permit().is_none());
    let background = DetachedWrites::default();
    background.pause();
    assert!(matches!(
        gate.admit_tick(&background),
        Some(WorkerMaintenanceAdmission::SafetyCleanup)
    ));
}

#[test]
fn disable_and_rollback_require_the_exact_observed_revision_and_digest() {
    let status = PluginAdminStatus {
        plugin_id: "example.worker".into(),
        revision: 4,
        active_version: Some("2.0.0".into()),
        active_package_sha256: Some("aa".repeat(32)),
        previous_version: Some("1.0.0".into()),
        previous_package_sha256: Some("bb".repeat(32)),
        state_sha256: None,
        requires_state_migration: false,
    };
    let mut command = PluginAdminCommand {
        plugin_id: status.plugin_id.clone(),
        action: PluginAdminAction::Disable,
        expected_revision: 3,
        target_version: "2.0.0".into(),
        package_sha256: "aa".repeat(32),
        command_digest: "cc".repeat(32),
    };
    assert_eq!(status.validate(&command), Err(PluginAdminError::Conflict));
    command.expected_revision = 4;
    assert_eq!(status.validate(&command), Ok(()));
    command.action = PluginAdminAction::Rollback;
    command.target_version = "1.0.0".into();
    assert_eq!(status.validate(&command), Err(PluginAdminError::Conflict));
    command.package_sha256 = "bb".repeat(32);
    assert_eq!(status.validate(&command), Ok(()));
    command.plugin_id = "different.worker".into();
    assert_eq!(status.validate(&command), Err(PluginAdminError::NotFound));
}
