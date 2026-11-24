//! 验证签名撤销跨进程重开、幂等回执和版本隔离。

use super::*;
use crate::{InstallDiagnosticKind, PluginPackagePin, PluginRevocationMode};
use std::{
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc,
    },
    time::Duration,
};

#[test]
fn dispatch_read_permits_share_the_revocation_fence() {
    let dir = tempfile::tempdir().unwrap();
    let (bytes, trust) = installable(b"shared read authorization");
    let writer = PluginInstallationStore::open(dir.path(), HostCompatibility::default()).unwrap();
    let receipt = writer
        .install_signed_package(&bytes, &trust)
        .unwrap()
        .receipt;
    let id = &receipt.plugin_id;
    let pin = PluginPackagePin {
        version: receipt.version,
        package_sha256: receipt.package_sha256,
    };
    let one = PluginInstallationStore::open(dir.path(), HostCompatibility::default()).unwrap();
    let two = PluginInstallationStore::open(dir.path(), HostCompatibility::default()).unwrap();
    one.load_pinned(id, &pin, &trust).unwrap();
    two.load_pinned(id, &pin, &trust).unwrap();
    let first = one.try_dispatch_read_permit(id, &pin).unwrap();
    let (send, receive) = mpsc::channel();
    let (first, second) = std::thread::scope(|scope| {
        scope.spawn(|| send.send(two.try_dispatch_read_permit(id, &pin)).unwrap());
        match receive.recv_timeout(Duration::from_secs(2)) {
            Ok(result) => (first, result.unwrap()),
            Err(error) => {
                drop(first);
                panic!("第二个读许可必须即时返回：{error}");
            }
        }
    });

    // 独立安装库句柄各自持有读锁。释放其中一个仍不能让撤销写锁通过。
    let assert_writer_blocked = || {
        assert!(matches!(
            writer.try_dispatch_publication_permit(id, &pin),
            Err(InstallationError::Io(error)) if error.kind() == std::io::ErrorKind::WouldBlock
        ));
    };
    assert_writer_blocked();
    drop(first);
    assert_writer_blocked();
    drop(second);

    let writing = writer.try_dispatch_publication_permit(id, &pin).unwrap();
    let (send, receive) = mpsc::channel();
    std::thread::scope(|scope| {
        scope.spawn(|| {
            send.send(one.try_dispatch_read_permit(id, &pin)).unwrap();
        });
        let result = receive.recv_timeout(Duration::from_secs(2));
        drop(writing);
        assert!(matches!(
            result.unwrap(),
            Err(InstallationError::Io(error)) if error.kind() == std::io::ErrorKind::WouldBlock
        ));
    });
    writer
        .revoke_installed_emergency(id, &pin, "read authorization withdrawn", &trust)
        .unwrap();
    for reader in [one, two] {
        assert!(matches!(
            reader.try_dispatch_read_permit(id, &pin),
            Err(InstallationError::Revoked)
        ));
    }
}

#[test]
fn pending_emergency_revocation_blocks_new_dispatch_readers() {
    let dir = tempfile::tempdir().unwrap();
    let (bytes, trust) = installable(b"write priority during active readers");
    let store = PluginInstallationStore::open(dir.path(), HostCompatibility::default()).unwrap();
    let receipt = store
        .install_signed_package(&bytes, &trust)
        .unwrap()
        .receipt;
    let id = &receipt.plugin_id;
    let pin = PluginPackagePin {
        version: receipt.version,
        package_sha256: receipt.package_sha256,
    };

    let (waiting, pending) = mpsc::channel();
    let checks = AtomicUsize::new(0);
    std::thread::scope(|scope| {
        let admitted = store.try_dispatch_read_permit(id, &pin).unwrap();
        let writer = scope.spawn(|| {
            store.revoke_installed_emergency_until(id, &pin, "priority test", &trust, || {
                // 已遇到一次 OS 独占锁冲突，证明写者已开始等待。
                if checks.fetch_add(1, Ordering::Relaxed) == 2 {
                    waiting.send(()).unwrap();
                }
                false
            })
        });
        pending.recv_timeout(Duration::from_secs(2)).unwrap();
        let refused = matches!(
            store.try_dispatch_read_permit(id, &pin),
            Err(InstallationError::Io(error)) if error.kind() == std::io::ErrorKind::WouldBlock
        );
        assert!(!store.is_dispatch_revoked(id, &pin).unwrap());
        drop(admitted);
        let (_, published) = writer.join().unwrap().unwrap();
        assert!(published);
        assert!(refused, "写者等待时不能接纳新共享读者");
    });
    assert!(matches!(
        store.try_dispatch_read_permit(id, &pin),
        Err(InstallationError::Revoked)
    ));
}

#[test]
fn sqlite_publication_permit_does_not_wait_behind_activation_writer() {
    let dir = tempfile::tempdir().unwrap();
    let (bytes, trust) = installable(b"worker state publication");
    let store = PluginInstallationStore::open(dir.path(), HostCompatibility::default()).unwrap();
    let receipt = store
        .install_signed_package(&bytes, &trust)
        .unwrap()
        .receipt;
    let pin = PluginPackagePin {
        version: receipt.version,
        package_sha256: receipt.package_sha256,
    };
    let id = &receipt.plugin_id;
    let held = store.dispatch_publication_permit(id, &pin).unwrap();
    let (send, receive) = mpsc::channel();
    std::thread::scope(|scope| {
        scope.spawn(|| {
            send.send(store.try_dispatch_publication_permit(id, &pin))
                .unwrap();
        });
        let result = receive.recv_timeout(Duration::from_secs(2));
        // 先释放反向锁，断言失败时也能等待测试线程正常退出。
        drop(held);
        assert!(matches!(
            result.unwrap(),
            Err(InstallationError::Io(error)) if error.kind() == std::io::ErrorKind::WouldBlock
        ));
    });
    assert!(store.try_dispatch_publication_permit(id, &pin).is_ok());
}

#[test]
fn emergency_waiter_interrupted_while_holding_no_lock_publishes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let (bytes, trust) = installable(b"interruptible emergency package");
    let store = PluginInstallationStore::open(dir.path(), HostCompatibility::default()).unwrap();
    let receipt = store
        .install_signed_package(&bytes, &trust)
        .unwrap()
        .receipt;
    let id = &receipt.plugin_id;
    let pin = PluginPackagePin {
        version: receipt.version,
        package_sha256: receipt.package_sha256,
    };
    let publication = store.dispatch_publication_permit(id, &pin).unwrap();
    let stop = AtomicBool::new(false);
    let checks = AtomicUsize::new(0);
    let (waiting, first_wait) = mpsc::channel();
    let (finished, result) = mpsc::channel();
    std::thread::scope(|scope| {
        scope.spawn(|| {
            let outcome = store.revoke_installed_emergency_until(
                id,
                &pin,
                "confirmed incident",
                &trust,
                || {
                    // 首轮 try_lock 已发现占用，才通知测试开始停机。
                    if checks.fetch_add(1, Ordering::Relaxed) == 2 {
                        waiting.send(()).unwrap();
                    }
                    stop.load(Ordering::Acquire)
                },
            );
            finished.send(outcome).unwrap();
        });
        let notified = first_wait.recv_timeout(Duration::from_secs(2));
        stop.store(true, Ordering::Release);
        let before_unlock = result.recv_timeout(Duration::from_secs(2));
        // 即使测试失败也先释放锁，避免线程作用域永久等待。
        drop(publication);
        notified.unwrap();
        assert!(matches!(
            before_unlock.unwrap(),
            Err(InstallationError::Io(error)) if error.kind() == std::io::ErrorKind::Interrupted
        ));
    });
    assert!(store.list_revocations().unwrap().is_empty());
    assert!(store.load_pinned(id, &pin, &trust).is_ok());
    assert!(store.try_dispatch_read_permit(id, &pin).is_ok());
}

#[test]
fn emergency_rechecks_stop_before_publishing_verified_evidence() {
    let dir = tempfile::tempdir().unwrap();
    let (bytes, trust) = installable(b"prepared emergency package");
    let store = PluginInstallationStore::open(dir.path(), HostCompatibility::default()).unwrap();
    let receipt = store
        .install_signed_package(&bytes, &trust)
        .unwrap()
        .receipt;
    let pin = PluginPackagePin {
        version: receipt.version,
        package_sha256: receipt.package_sha256,
    };
    let checks = AtomicUsize::new(0);
    let result = store.revoke_installed_emergency_until(
        &receipt.plugin_id,
        &pin,
        "confirmed incident",
        &trust,
        // 前三次锁检查放行，原子发布前模拟收到停机。
        || checks.fetch_add(1, Ordering::Relaxed) >= 3,
    );
    assert!(matches!(
        result,
        Err(InstallationError::Io(error)) if error.kind() == std::io::ErrorKind::Interrupted
    ));
    assert!(store.list_revocations().unwrap().is_empty());
}

#[test]
fn emergency_receipt_latches_exact_package_before_any_reader_observes_disk() {
    let dir = tempfile::tempdir().unwrap();
    let (bytes, trust) = installable(b"latched emergency package");
    let store = PluginInstallationStore::open(dir.path(), HostCompatibility::default()).unwrap();
    let receipt = store
        .install_signed_package(&bytes, &trust)
        .unwrap()
        .receipt;
    let pin = PluginPackagePin {
        version: receipt.version,
        package_sha256: receipt.package_sha256,
    };
    let id = &receipt.plugin_id;
    store
        .revoke_installed_emergency(id, &pin, "confirmed incident", &trust)
        .unwrap();
    let path = revocation_marker(dir.path());
    let original = std::fs::read(&path).unwrap();
    std::fs::remove_file(&path).unwrap();

    assert!(store.is_dispatch_revoked(id, &pin).unwrap());
    assert!(matches!(
        store.load_pinned(id, &pin, &trust),
        Err(ActivationError::Installation(InstallationError::Revoked))
    ));
    assert!(matches!(
        store.install_signed_package(&bytes, &trust),
        Err(InstallationError::Revoked)
    ));
    assert!(store.list_revocations().is_err());
    assert!(
        store
            .revoke_installed_emergency(id, &pin, "confirmed incident", &trust)
            .is_err()
    );

    let mut altered: serde_json::Value = serde_json::from_slice(&original).unwrap();
    altered["reason"] = serde_json::json!("replaced evidence");
    std::fs::write(&path, serde_json::to_vec(&altered).unwrap()).unwrap();
    assert!(store.is_dispatch_revoked(id, &pin).unwrap());
    assert!(store.list_revocations().is_err());
    std::fs::write(&path, original).unwrap();
    assert_eq!(store.list_revocations().unwrap().len(), 1);
}

#[test]
fn emergency_receipts_persist_and_cannot_be_replayed_as_standard() {
    let dir = tempfile::tempdir().unwrap();
    let (bytes, trust) = installable(b"emergency package");
    let store = PluginInstallationStore::open(dir.path(), HostCompatibility::default()).unwrap();
    let receipt = store
        .install_signed_package(&bytes, &trust)
        .unwrap()
        .receipt;
    let pin = PluginPackagePin {
        version: receipt.version,
        package_sha256: receipt.package_sha256,
    };
    let (emergency, published) = store
        .revoke_installed_emergency(&receipt.plugin_id, &pin, "confirmed incident", &trust)
        .unwrap();
    assert_eq!(emergency.mode, PluginRevocationMode::Emergency);
    assert!(published);
    drop(store);

    let store = PluginInstallationStore::open(dir.path(), HostCompatibility::default()).unwrap();
    assert_eq!(
        store.list_revocations().unwrap(),
        std::slice::from_ref(&emergency)
    );
    assert_eq!(
        store
            .revoke_installed_emergency(&receipt.plugin_id, &pin, "confirmed incident", &trust)
            .unwrap(),
        (emergency, false)
    );
    assert!(matches!(
        store.revoke_installed(&receipt.plugin_id, &pin, "confirmed incident", &trust),
        Err(InstallationError::RevocationConflict)
    ));
}

#[test]
fn exact_revocation_survives_reopening_and_blocks_reinstallation() {
    let dir = tempfile::tempdir().unwrap();
    let (bytes, trust) = installable(b"revoked artifact");
    let store = PluginInstallationStore::open(dir.path(), HostCompatibility::default()).unwrap();
    let installed = store.install_signed_package(&bytes, &trust).unwrap();
    let mut pin = PluginPackagePin {
        version: installed.receipt.version,
        package_sha256: "1".repeat(64),
    };
    assert!(
        store
            .revoke_installed("example.tool", &pin, "release withdrawn", &trust)
            .is_err()
    );
    store
        .load_verified("example.tool", "1.2.3", &trust)
        .unwrap();
    pin.package_sha256 = installed.receipt.package_sha256;
    assert!(!store.is_dispatch_revoked("example.tool", &pin).unwrap());
    drop(
        store
            .dispatch_publication_permit("example.tool", &pin)
            .unwrap(),
    );
    let record = store
        .revoke_installed("example.tool", &pin, "release withdrawn", &trust)
        .unwrap();
    assert_eq!(record.mode, PluginRevocationMode::Standard);
    assert!(serde_json::to_value(&record).unwrap().get("mode").is_none());
    assert!(matches!(
        store.revoke_installed_emergency("example.tool", &pin, "release withdrawn", &trust),
        Err(InstallationError::RevocationConflict)
    ));
    drop(store);

    let store = PluginInstallationStore::open(dir.path(), HostCompatibility::default()).unwrap();
    assert!(store.is_dispatch_revoked("example.tool", &pin).unwrap());
    assert!(matches!(
        store.dispatch_publication_permit("example.tool", &pin),
        Err(InstallationError::Revoked)
    ));
    let mut mismatched = pin.clone();
    mismatched.package_sha256 = "1".repeat(64);
    assert!(matches!(
        store.is_dispatch_revoked("example.tool", &mismatched),
        Err(InstallationError::RevocationConflict)
    ));
    // 原命令已验签，信任根轮换后仍能恢复同一撤销回执。
    let replay = store
        .revoke_installed(
            "example.tool",
            &pin,
            "release withdrawn",
            &TrustedKeyRing::default(),
        )
        .unwrap();
    assert_eq!(replay, record);
    assert!(matches!(
        store.load_verified("example.tool", "1.2.3", &trust),
        Err(InstallationError::Revoked)
    ));
    assert!(store.load_pinned("example.tool", &pin, &trust).is_err());
    assert!(matches!(
        store.install_signed_package(&bytes, &trust),
        Err(InstallationError::Revoked)
    ));
    assert!(
        store
            .revoke_installed("example.tool", &pin, "different reason", &trust)
            .is_err()
    );
    let list = store.list_verified(&trust).unwrap();
    assert!(list.verified.is_empty());
    assert_eq!(list.rejected[0].kind, InstallDiagnosticKind::Revoked);
    let info = list.rejected[0].revocation.as_ref().unwrap();
    assert_eq!(
        (&*info.plugin_id, &*info.version),
        ("example.tool", "1.2.3")
    );
    assert_eq!(info.package_sha256, pin.package_sha256);
}

#[test]
fn revoked_previous_package_remains_history_but_cannot_be_rolled_back() {
    let dir = tempfile::tempdir().unwrap();
    let store = PluginInstallationStore::open(dir.path(), HostCompatibility::default()).unwrap();
    let install = |version| {
        let (bytes, trust) = signed_installable_version_with(
            format!("artifact-{version}").as_bytes(),
            "schemas/config.schema.json",
            version,
            |yaml| yaml.replace("state_migration: supported", "state_migration: none"),
        );
        let report = store.install_signed_package(&bytes, &trust).unwrap();
        (
            PluginPackagePin {
                version: report.receipt.version,
                package_sha256: report.receipt.package_sha256,
            },
            trust,
        )
    };
    let id = "example.tool";
    let (old, trust) = install("1.2.3");
    let (new, _) = install("1.2.4");
    let initial = store.initialize_activation(id, &old, &trust).unwrap();
    let active = store
        .publish_activation(id, Some(&initial), None, Some(&new), &trust)
        .unwrap();
    store
        .revoke_installed(id, &old, "withdrawn", &trust)
        .unwrap();
    assert!(store.historical_state_schema(id, &old, &trust).is_ok());
    assert_eq!(
        store
            .with_verified_activation(id, &trust, |selection| selection.cloned())
            .unwrap(),
        Some(active.clone())
    );
    assert!(
        store
            .publish_activation(id, Some(&active), None, Some(&old), &trust)
            .is_err()
    );
    assert!(store.load_pinned(id, &new, &trust).is_ok());
    std::fs::remove_file(revocation_marker(dir.path())).unwrap();
    assert!(
        store
            .publish_activation(id, Some(&active), None, Some(&old), &trust)
            .is_err()
    );
    assert!(store.load_pinned(id, &new, &trust).is_ok());
    assert_eq!(store.activation(id).unwrap(), Some(active));
}

fn revocation_marker(directory: &std::path::Path) -> std::path::PathBuf {
    std::fs::read_dir(directory)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| {
            path.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with(".revoked-")
        })
        .unwrap()
}

#[test]
fn emergency_history_survives_a_host_api_upgrade_without_authorizing_old_execution() {
    let folder = tempfile::tempdir().unwrap();
    let id = "example.tool";
    let signed = |version, range: &str| {
        signed_installable_version_with(
            format!("worker-{version}").as_bytes(),
            "schemas/config.schema.json",
            version,
            |yaml| {
                yaml.replace("state_migration: supported", "state_migration: none")
                    .replace(">=1.0.0 <2.0.0", range)
            },
        )
    };
    let old_host =
        PluginInstallationStore::open(folder.path(), HostCompatibility::default()).unwrap();
    let (old, trust) = signed("1.2.3", ">=1.0.0 <2.0.0");
    let (incompatible, _) = signed("1.2.4", ">=1.0.0 <2.0.0");
    let pin = |receipt: InstallReceipt| PluginPackagePin {
        version: receipt.version,
        package_sha256: receipt.package_sha256,
    };
    let old = pin(old_host
        .install_signed_package(&old, &trust)
        .unwrap()
        .receipt);
    let incompatible = pin(old_host
        .install_signed_package(&incompatible, &trust)
        .unwrap()
        .receipt);
    let initial = old_host.initialize_activation(id, &old, &trust).unwrap();
    old_host
        .revoke_installed_emergency(id, &old, "fixture security incident", &trust)
        .unwrap();

    let upgraded_host = HostCompatibility::new(
        "9.0.0",
        &format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH),
        "codeagent.v1.worker",
    )
    .unwrap();
    let store = PluginInstallationStore::open(folder.path(), upgraded_host).unwrap();
    let history = store
        .emergency_worker_baseline(id, &old, &trust)
        .unwrap()
        .unwrap();
    assert_eq!(history.runtime_kind, RuntimeKind::Worker);
    assert_eq!(
        store
            .with_verified_activation(id, &trust, |saved| saved.cloned())
            .unwrap(),
        Some(initial.clone())
    );
    assert!(
        store
            .publish_activation(id, Some(&initial), None, Some(&incompatible), &trust)
            .is_err()
    );
    let (new, _) = signed("1.2.5", ">=9.0.0 <10.0.0");
    let new = pin(store.install_signed_package(&new, &trust).unwrap().receipt);
    let revised = store
        .publish_activation(id, Some(&initial), None, Some(&new), &trust)
        .unwrap();
    assert_eq!(revised.active, Some(new.clone()));
    assert_eq!(revised.previous, Some(old.clone()));
    assert!(store.load_pinned(id, &new, &trust).is_ok());
    assert!(store.load_pinned(id, &old, &trust).is_err());
    assert!(
        store
            .publish_activation(id, Some(&revised), None, Some(&old), &trust)
            .is_err()
    );
}

#[test]
fn an_installed_version_can_be_revoked_after_the_host_api_changes() {
    let dir = tempfile::tempdir().unwrap();
    let (archive, trust) = installable(b"legacy Worker");
    let old = PluginInstallationStore::open(dir.path(), HostCompatibility::default()).unwrap();
    let receipt = old
        .install_signed_package(&archive, &trust)
        .unwrap()
        .receipt;
    let host = HostCompatibility::new(
        "9.0.0",
        &format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH),
        "codeagent.v1.worker",
    )
    .unwrap();
    let new = PluginInstallationStore::open(dir.path(), host).unwrap();
    let pin = PluginPackagePin {
        version: receipt.version,
        package_sha256: receipt.package_sha256,
    };
    assert!(matches!(
        new.load_verified(&receipt.plugin_id, &pin.version, &trust),
        Err(InstallationError::IncompatibleHost(_))
    ));
    new.revoke_installed(&receipt.plugin_id, &pin, "withdrawn", &trust)
        .unwrap();
    assert!(new.is_revoked(&receipt.plugin_id, &pin.version).unwrap());
    let historical = new
        .verified_revoked_manifest(&receipt.plugin_id, &pin, &trust)
        .unwrap()
        .unwrap();
    assert_eq!(historical.runtime_kind, RuntimeKind::Worker);
    assert!(
        new.verified_revoked_manifest(&receipt.plugin_id, &pin, &TrustedKeyRing::default())
            .is_err()
    );
    let wrong = PluginPackagePin {
        package_sha256: "a".repeat(64),
        ..pin
    };
    assert!(matches!(
        new.verified_revoked_manifest(&receipt.plugin_id, &wrong, &trust),
        Err(InstallationError::RevocationConflict)
    ));
}
