//! 活动选择与 ZIP 安装独立持久化，重启时不会根据版本号自动改路由。

use super::*;

const ID: &str = "example.tool";

#[test]
fn required_state_migration_binds_the_staged_digest_to_the_same_activation_revision() {
    let dir = tempfile::tempdir().unwrap();
    let store = PluginInstallationStore::open(dir.path(), HostCompatibility::default()).unwrap();
    let (old, _) = installed(&store, "1.2.3");
    let (new, trust) = install_fixture(&store, "2.0.0", |yaml| {
        yaml.replace("state_migration: supported", "state_migration: required")
    });
    assert!(matches!(
        store.initialize_worker_activation_if(ID, &old, &trust, || None::<()>),
        Err(ActivationError::Conflict)
    ));
    assert_eq!(store.activation(ID).unwrap(), None);
    let before = store.initialize_activation(ID, &old, &trust).unwrap();
    let command_digest = "a".repeat(64);
    let state_sha256 = "b".repeat(64);
    let migration = || PluginActivationMigration {
        command_digest: &command_digest,
        state_sha256: &state_sha256,
    };
    assert!(matches!(
        store.publish_activation_with_migration_if(
            ID,
            Some(&before),
            None,
            &new,
            &trust,
            migration(),
            || None::<()>,
        ),
        Err(ActivationError::Conflict)
    ));
    assert_eq!(store.activation(ID).unwrap(), Some(before.clone()));
    assert!(matches!(
        store.publish_activation_with_command(
            ID,
            Some(&before),
            None,
            Some(&new),
            &trust,
            &command_digest
        ),
        Err(ActivationError::NotReplaceable)
    ));
    let selected = store
        .publish_activation_with_migration(ID, Some(&before), None, &new, &trust, migration())
        .unwrap();
    assert_eq!(selected.revision, 1);
    let proof = selected.last_command.as_ref().unwrap();
    assert_eq!(proof.state_sha256.as_deref(), Some(state_sha256.as_str()));
    assert_eq!(proof.command_digest, command_digest);
    assert_eq!(proof.previous.as_ref(), Some(&old));
    assert!(matches!(
        store.publish_activation_with_retained_state_if(
            ID,
            &selected,
            None,
            &trust,
            migration(),
            || None::<()>,
        ),
        Err(ActivationError::Conflict)
    ));
    assert_eq!(
        store
            .with_verified_activation(ID, &trust, |record| record.cloned())
            .unwrap(),
        Some(selected)
    );

    let published = fs::read_dir(dir.path())
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| path.extension().is_some_and(|ext| ext == "json"))
        .unwrap();
    let mut record: serde_json::Value =
        serde_json::from_slice(&fs::read(&published).unwrap()).unwrap();
    record["selection"]["last_command"]
        .as_object_mut()
        .unwrap()
        .remove("state_sha256");
    fs::write(published, serde_json::to_vec(&record).unwrap()).unwrap();
    assert!(matches!(
        store.with_verified_activation(ID, &trust, |_| ()),
        Err(ActivationError::InvalidRecord)
    ));
}

fn installed(store: &PluginInstallationStore, version: &str) -> (PluginPackagePin, TrustedKeyRing) {
    install_fixture(store, version, |yaml| {
        yaml.replace("state_migration: supported", "state_migration: none")
    })
}

fn install_fixture(
    store: &PluginInstallationStore,
    version: &str,
    customize: impl FnOnce(String) -> String,
) -> (PluginPackagePin, TrustedKeyRing) {
    let (zip, trust) = signed_installable_version_with(
        version.as_bytes(),
        "schemas/config.schema.json",
        version,
        customize,
    );
    let installed = store.install_signed_package(&zip, &trust).unwrap();
    let pin = PluginPackagePin {
        version: installed.receipt.version,
        package_sha256: installed.receipt.package_sha256,
    };
    (pin, trust)
}

#[test]
fn command_digest_is_published_in_the_same_revision_and_survives_automatic_rollback() {
    let dir = tempfile::tempdir().unwrap();
    let open = || PluginInstallationStore::open(dir.path(), HostCompatibility::default()).unwrap();
    let store = open();
    let (original, trust) = installed(&store, "1.2.3");
    let (next, _) = installed(&store, "2.0.0");
    let command = "d".repeat(64);
    assert!(matches!(
        store.publish_activation_with_command(
            ID,
            None,
            Some(&original),
            Some(&next),
            &trust,
            "bad"
        ),
        Err(ActivationError::InvalidRecord)
    ));
    let published = store
        .publish_activation_with_command(ID, None, Some(&original), Some(&next), &trust, &command)
        .unwrap();
    assert_eq!(published.revision, 1);
    let evidence = published.last_command.as_ref().unwrap();
    assert_eq!(evidence.command_digest, command);
    assert_eq!(evidence.revision, 1);
    assert_eq!(evidence.active.as_ref(), Some(&next));
    assert_eq!(
        open()
            .with_verified_activation(ID, &trust, |selection| selection.cloned())
            .unwrap(),
        Some(published.clone())
    );
    assert!(matches!(
        store.publish_activation_with_command(
            ID,
            Some(&published),
            None,
            Some(&next),
            &trust,
            &command
        ),
        Err(ActivationError::Conflict)
    ));
    let automatic = store
        .publish_activation(ID, Some(&published), None, Some(&original), &trust)
        .unwrap();
    assert_eq!(automatic.revision, 2);
    assert_eq!(automatic.last_command, published.last_command);
}

#[test]
fn first_admin_command_uses_a_durable_revision_zero_without_switching_pins() {
    let dir = tempfile::tempdir().unwrap();
    let open = || PluginInstallationStore::open(dir.path(), HostCompatibility::default()).unwrap();
    let store = open();
    let (old, trust) = installed(&store, "1.2.3");
    let (next, _) = installed(&store, "2.0.0");
    assert_eq!(store.activation(ID).unwrap(), None);
    let base = store.initialize_activation(ID, &old, &trust).unwrap();
    assert_eq!(base.revision, 0);
    assert_eq!(base.active.as_ref(), Some(&old));
    assert!(base.previous.is_none() && base.last_command.is_none());
    assert_eq!(
        open().initialize_activation(ID, &old, &trust).unwrap(),
        base
    );
    assert!(matches!(
        store.initialize_activation(ID, &next, &trust),
        Err(ActivationError::Conflict)
    ));
    let published = store
        .publish_activation_with_command(
            ID,
            Some(&base),
            None,
            Some(&next),
            &trust,
            &"b".repeat(64),
        )
        .unwrap();
    assert_eq!(published.revision, 1);
    assert_eq!(published.previous.as_ref(), Some(&old));
}

#[test]
fn verified_recovery_holds_the_same_lock_as_independent_activation_writers() {
    use std::{sync::mpsc, time::Duration};

    let dir = tempfile::tempdir().unwrap();
    let open = || PluginInstallationStore::open(dir.path(), HostCompatibility::default()).unwrap();
    let (old, trust) = installed(&open(), "1.2.3");
    let (next, _) = installed(&open(), "2.0.0");
    let store = open();
    let before = store
        .publish_activation(ID, None, None, Some(&old), &trust)
        .unwrap();
    let (reading, entered) = mpsc::channel();
    let (release, held) = mpsc::channel();
    let (writing, started) = mpsc::channel();
    let (finished, committed) = mpsc::channel();
    std::thread::scope(|scope| {
        let original = before.clone();
        let trust = &trust;
        scope.spawn(move || {
            store
                .with_verified_activation(ID, trust, |selection| {
                    assert_eq!(selection, Some(&original));
                    reading.send(()).unwrap();
                    held.recv().unwrap();
                })
                .unwrap();
        });
        entered.recv().unwrap();
        let writer = open();
        scope.spawn(move || {
            writing.send(()).unwrap();
            let selected = writer.publish_activation(ID, Some(&before), None, Some(&next), trust);
            finished.send(selected).unwrap();
        });
        started.recv().unwrap();
        let blocked = committed.recv_timeout(Duration::from_millis(40)).is_err();
        release.send(()).unwrap();
        assert!(blocked);
        let after = committed
            .recv_timeout(Duration::from_secs(5))
            .unwrap()
            .unwrap();
        assert_eq!(after.revision, 2);
    });
}

#[test]
fn command_guard_runs_under_the_activation_lock_and_preserves_the_previous_receipt() {
    use std::{
        sync::{
            atomic::{AtomicBool, Ordering},
            mpsc,
        },
        time::Duration,
    };

    let dir = tempfile::tempdir().unwrap();
    let open = || PluginInstallationStore::open(dir.path(), HostCompatibility::default()).unwrap();
    let (original, trust) = installed(&open(), "1.2.3");
    let (next, _) = installed(&open(), "2.0.0");
    let first = "a".repeat(64);
    let pending = "b".repeat(64);
    let before = open()
        .publish_activation_with_command(ID, None, None, Some(&original), &trust, &first)
        .unwrap();
    let ready = AtomicBool::new(true);
    let (reading, entered) = mpsc::channel();
    let (release, held) = mpsc::channel();
    let (writing, started) = mpsc::channel();
    let (guarded, guard_called) = mpsc::channel();

    let result = std::thread::scope(|scope| {
        let reader = open();
        let trust = &trust;
        scope.spawn(move || {
            reader
                .with_verified_activation(ID, trust, |_| {
                    reading.send(()).unwrap();
                    held.recv().unwrap();
                })
                .unwrap();
        });
        entered.recv().unwrap();
        let writer = open();
        let (before, next, pending, ready, root) = (&before, &next, &pending, &ready, dir.path());
        let task = scope.spawn(move || {
            writing.send(()).unwrap();
            writer.publish_activation_with_command_if(
                ID,
                Some(before),
                None,
                Some(next),
                trust,
                pending,
                || {
                    guarded.send(()).unwrap();
                    // 已准备好原子替换的暂存文件，等待期间的失效必须阻止替换。
                    assert!(fs::read_dir(root).unwrap().any(|entry| {
                        entry
                            .unwrap()
                            .file_name()
                            .to_string_lossy()
                            .starts_with(".activation-")
                    }));
                    ready.load(Ordering::Acquire).then_some(())
                },
            )
        });
        started.recv().unwrap();
        let guarded_early = guard_called.recv_timeout(Duration::from_millis(40)).is_ok();
        ready.store(false, Ordering::Release);
        release.send(()).unwrap();
        assert!(!guarded_early);
        guard_called.recv_timeout(Duration::from_secs(5)).unwrap();
        task.join().unwrap()
    });
    assert!(matches!(result, Err(ActivationError::Conflict)));
    assert_eq!(open().activation(ID).unwrap(), Some(before.clone()));

    let committed = open()
        .publish_activation_with_command_if(
            ID,
            Some(&before),
            None,
            Some(&next),
            &trust,
            &pending,
            || Some(()),
        )
        .unwrap();
    assert_eq!(committed.revision, before.revision + 1);
    assert_eq!(
        committed.last_command.as_ref().unwrap().command_digest,
        pending
    );
}

#[test]
fn rejects_required_migration_and_fixed_releases_before_changing_selection() {
    let dir = tempfile::tempdir().unwrap();
    let store = PluginInstallationStore::open(dir.path(), HostCompatibility::default()).unwrap();
    let (original, _) = installed(&store, "1.2.3");
    let (required, trust) = install_fixture(&store, "2.0.0", |yaml| {
        yaml.replace("state_migration: supported", "state_migration: required")
    });
    let (fixed, _) = install_fixture(&store, "3.0.0", |yaml| {
        yaml.replace("state_migration: supported", "state_migration: none")
            .replace("replace_policy: allowlisted", "replace_policy: fixed")
    });
    for candidate in [&required, &fixed] {
        assert!(matches!(
            store.publish_activation(ID, None, Some(&original), Some(candidate), &trust),
            Err(ActivationError::NotReplaceable)
        ));
    }
    assert!(matches!(
        store.publish_activation(ID, None, Some(&fixed), None, &trust),
        Err(ActivationError::NotReplaceable)
    ));
    assert_eq!(store.activation(ID).unwrap(), None);
}

#[test]
fn racing_writers_resolve_to_one_version() {
    let dir = tempfile::tempdir().unwrap();
    let open = || PluginInstallationStore::open(dir.path(), HostCompatibility::default()).unwrap();
    let (original, trust) = installed(&open(), "1.2.3");
    let (one, _) = installed(&open(), "2.0.0");
    let (two, _) = installed(&open(), "3.0.0");
    let barrier = Barrier::new(2);
    let (a, b) = std::thread::scope(|scope| {
        let activate = |target: &PluginPackagePin| {
            let store = open();
            barrier.wait();
            store.publish_activation(ID, None, Some(&original), Some(target), &trust)
        };
        let writer = scope.spawn(move || activate(&one));
        let other = activate(&two);
        (writer.join().unwrap(), other)
    });
    let selected = match (a, b) {
        (Ok(record), Err(ActivationError::Conflict))
        | (Err(ActivationError::Conflict), Ok(record)) => record,
        results => panic!("expected one committed selection and one stale write, got {results:?}"),
    };
    assert_eq!(open().activation(ID).unwrap(), Some(selected));
}

#[test]
fn damage_to_a_persisted_record_is_distinct_from_an_unselected_release() {
    let dir = tempfile::tempdir().unwrap();
    let store = PluginInstallationStore::open(dir.path(), HostCompatibility::default()).unwrap();
    let (pin, trust) = installed(&store, "1.2.3");
    store
        .publish_activation(ID, None, None, Some(&pin), &trust)
        .unwrap();
    let record = fs::read_dir(dir.path())
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| path.extension().is_some_and(|ext| ext == "json"))
        .unwrap();
    let mut json: serde_json::Value = serde_json::from_slice(&fs::read(&record).unwrap()).unwrap();
    json["selection"].as_object_mut().unwrap().remove("active");
    fs::write(record, serde_json::to_vec(&json).unwrap()).unwrap();
    assert!(matches!(
        store.activation(ID),
        Err(ActivationError::InvalidRecord)
    ));
    assert!(matches!(
        store.publish_activation(ID, None, None, Some(&pin), &trust),
        Err(ActivationError::InvalidRecord)
    ));
}

#[test]
fn persists_selection_disable_and_rollback_with_exact_pins_and_cas() {
    let dir = tempfile::tempdir().unwrap();
    let open = || PluginInstallationStore::open(dir.path(), HostCompatibility::default()).unwrap();
    let store = open();
    let (original, _) = installed(&store, "1.2.3");
    let (next, trust) = installed(&store, "2.0.0");
    assert_eq!(store.activation(ID).unwrap(), None);
    let activated = store
        .publish_activation(ID, None, Some(&original), Some(&next), &trust)
        .unwrap();
    assert_eq!(activated.active.as_ref(), Some(&next));
    assert_eq!(activated.previous.as_ref(), Some(&original));
    assert_eq!(activated.revision, 1);
    assert!(matches!(
        open().publish_activation(ID, None, Some(&original), None, &trust),
        Err(ActivationError::Conflict)
    ));
    let store = open();
    assert_eq!(store.activation(ID).unwrap(), Some(activated.clone()));
    let disabled = store
        .publish_activation(ID, Some(&activated), None, None, &trust)
        .unwrap();
    assert_eq!(disabled.active, None);
    assert_eq!(disabled.previous.as_ref(), Some(&next));
    let store = open();
    assert_eq!(store.activation(ID).unwrap(), Some(disabled.clone()));
    assert_eq!(
        store
            .publish_activation(ID, Some(&disabled), None, None, &trust)
            .unwrap(),
        disabled
    );
    let rolled_back = store
        .publish_activation(
            ID,
            Some(&disabled),
            None,
            disabled.previous.as_ref(),
            &trust,
        )
        .unwrap();
    assert_eq!(rolled_back.active.as_ref(), Some(&next));
    assert_eq!(rolled_back.revision, 3);
    // 安装更高版本只增加库存，重新打开仍恢复人工选定的版本。
    installed(&store, "3.0.0");
    assert_eq!(open().activation(ID).unwrap(), Some(rolled_back));
}

#[test]
fn verifies_exact_hash_and_current_signing_root_before_publication() {
    let dir = tempfile::tempdir().unwrap();
    let store = PluginInstallationStore::open(dir.path(), HostCompatibility::default()).unwrap();
    let (pin, trust) = installed(&store, "1.2.3");
    let wrong_pin = PluginPackagePin {
        package_sha256: "0".repeat(64),
        ..pin.clone()
    };
    assert!(matches!(
        store.publish_activation(ID, None, None, Some(&wrong_pin), &trust),
        Err(ActivationError::DigestMismatch)
    ));
    assert!(
        store
            .publish_activation(ID, None, None, Some(&pin), &TrustedKeyRing::default())
            .is_err()
    );
    assert_eq!(store.activation(ID).unwrap(), None);
    store
        .publish_activation(ID, None, None, Some(&pin), &trust)
        .unwrap();
    assert!(
        store
            .load_pinned(ID, &pin, &TrustedKeyRing::default())
            .is_err()
    );
    assert_eq!(
        store
            .load_pinned(ID, &pin, &trust)
            .unwrap()
            .package_sha256(),
        pin.package_sha256
    );
}
