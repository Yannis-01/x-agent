#[cfg(any(target_os = "linux", target_os = "macos"))]
use codeagent_plugin_updates_and_operations::release_install::UninstallOutcome;
#[cfg(unix)]
use codeagent_plugin_updates_and_operations::release_install::{
    ActivationOutcome, native_package_type,
};
use codeagent_plugin_updates_and_operations::release_install::{
    Build, Phase, PrepareOutcome, ReleaseInstall, ReleaseSelection, UpdateTask, native_target,
};
use ed25519_dalek::{Signer, SigningKey};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs,
    io::{Cursor, Write},
};
use zip::{CompressionMethod, System, ZipWriter, write::SimpleFileOptions};

#[path = "release_install/legacy_tasks.rs"]
mod legacy_tasks;

#[cfg(unix)]
#[path = "release_install/retention.rs"]
mod retention;

#[cfg(unix)]
#[path = "release_install/tool_refresh.rs"]
mod tool_refresh;

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[path = "release_install/tar_archive.rs"]
mod tar_archive;

#[cfg(windows)]
#[path = "release_install/windows_installer.rs"]
mod windows_installer;

#[cfg(target_os = "linux")]
#[path = "release_install/linux_installer.rs"]
mod linux_installer;

#[test]
fn only_the_signed_native_build_is_published_and_prepare_is_idempotent() {
    let root = tempfile::tempdir().unwrap();
    let install = ReleaseInstall::open(root.path()).unwrap();
    let build = build("3.0.0", 'a');
    let (zip, signature) = signed_archive(&build, b"fixture", None);
    let key = signing_key().verifying_key().to_bytes();
    let zip_digest = hex::encode(Sha256::digest(&zip));

    let mut damaged = zip.clone();
    damaged[0] ^= 1;
    assert!(
        install
            .prepare(damaged.as_slice(), &signature, &key, None, Some(&build))
            .is_err()
    );
    assert_eq!(install.status().unwrap().state, Phase::Failed);
    assert!(install.current().unwrap().is_none());

    assert_eq!(
        install
            .prepare(
                zip.as_slice(),
                &signature,
                &key,
                Some(&zip_digest),
                Some(&build)
            )
            .unwrap(),
        PrepareOutcome::Staged
    );
    assert_eq!(
        install
            .prepare(zip.as_slice(), &signature, &key, Some(&zip_digest), None)
            .unwrap(),
        PrepareOutcome::Staged
    );
    assert!(
        install
            .prepare(
                zip.as_slice(),
                &signature,
                &key,
                Some(&"0".repeat(64)),
                Some(&build)
            )
            .is_err()
    );
    let status = install.status().unwrap();
    assert_eq!(status.generation, 2);
    assert_eq!(status.state, Phase::Staged);
    assert_eq!(status.candidate, Some(build));
    assert!(install.current().unwrap().is_none());
    let diagnostics = install.diagnose().unwrap();
    let events = diagnostics["recent_install_events"].as_array().unwrap();
    assert!(events.iter().any(|event| event["phase"] == "staged"));
    assert!(
        events
            .iter()
            .any(|event| event["phase"] == "verifying_artifact")
    );
}

#[cfg(unix)]
#[test]
fn staged_archive_missing_its_manifest_cannot_activate() {
    let root = tempfile::tempdir().unwrap();
    let install = ReleaseInstall::open(root.path()).unwrap();
    let candidate = build("4.0.0", 'b');
    stage(&install, &candidate, b"#!/bin/sh\nexit 0\n");
    fs::remove_file(
        root.path()
            .join("versions")
            .join(&candidate.version)
            .join(&candidate.commit_id)
            .join("release.json"),
    )
    .unwrap();

    assert_eq!(
        install.activate_pending().unwrap(),
        ActivationOutcome::RolledBack
    );
    let status = install.status().unwrap();
    assert_eq!(status.state, Phase::Failed);
    assert_eq!(
        status.last_failure_reason.as_deref(),
        Some("invalid_staged_release_manifest")
    );
    assert!(install.current().unwrap().is_none());
}

#[test]
fn offline_prepare_rejects_a_different_installed_release_key() {
    let root = tempfile::tempdir().unwrap();
    let install = ReleaseInstall::open(root.path()).unwrap();
    let build = build("4.0.0", 'b');
    let (zip, signature) = signed_archive(&build, b"fixture", None);
    fs::write(root.path().join("release-public-key.hex"), "bb".repeat(32)).unwrap();

    let error = install
        .prepare(
            zip.as_slice(),
            &signature,
            &signing_key().verifying_key().to_bytes(),
            None,
            Some(&build),
        )
        .unwrap_err();
    assert_eq!(error.kind(), std::io::ErrorKind::PermissionDenied);
    assert_ne!(install.status().unwrap().state, Phase::Staged);
}

/// The bundled ripgrep travels in the archive as an ordinary `bin/` member.
/// `prepare` parses the archive and runs the full layout check, which is the
/// step that rejected the member before the layout allowed it; extraction into
/// the version directory happens later, at activation.
#[test]
fn an_archive_carrying_the_bundled_ripgrep_passes_the_layout_check() {
    let root = tempfile::tempdir().unwrap();
    let install = ReleaseInstall::open(root.path()).unwrap();
    let build = build("3.1.0", 'c');
    let key = signing_key().verifying_key().to_bytes();
    let (zip, signature) =
        signed_archive_with_tools(&build, b"fixture", Some("product-layout"), &["rg"]);

    assert_eq!(
        install
            .prepare(zip.as_slice(), &signature, &key, None, Some(&build))
            .unwrap(),
        PrepareOutcome::Staged
    );
}

/// Archives published before ripgrep was bundled must still install, so a
/// rollback to them keeps working.
#[test]
fn an_archive_without_the_bundled_ripgrep_still_installs() {
    let root = tempfile::tempdir().unwrap();
    let install = ReleaseInstall::open(root.path()).unwrap();
    let build = build("3.1.1", 'd');
    let key = signing_key().verifying_key().to_bytes();
    let (zip, signature) = signed_archive(&build, b"fixture", Some("product-layout"));

    assert_eq!(
        install
            .prepare(zip.as_slice(), &signature, &key, None, Some(&build))
            .unwrap(),
        PrepareOutcome::Staged
    );
}

/// Only ripgrep itself is accepted as an extra executable; the allowance must
/// not open the layout to arbitrary `bin/` members.
#[test]
fn an_unrelated_executable_beside_the_product_is_still_rejected() {
    let root = tempfile::tempdir().unwrap();
    let install = ReleaseInstall::open(root.path()).unwrap();
    let build = build("3.1.2", 'e');
    let key = signing_key().verifying_key().to_bytes();
    let (zip, signature) =
        signed_archive_with_tools(&build, b"fixture", Some("product-layout"), &["not-rg"]);

    assert!(
        install
            .prepare(zip.as_slice(), &signature, &key, None, Some(&build))
            .is_err()
    );
    assert_eq!(install.status().unwrap().state, Phase::Failed);
    assert!(
        fs::read_dir(root.path().join("versions"))
            .unwrap()
            .next()
            .is_none()
    );
}

#[test]
fn signed_traversal_and_signed_wrong_platform_do_not_publish_any_files() {
    let root = tempfile::tempdir().unwrap();
    let install = ReleaseInstall::open(root.path()).unwrap();
    let build = build("3.0.1", 'b');
    let key = signing_key().verifying_key().to_bytes();

    for invalid in ["../escaped", "wrong-platform"] {
        let (zip, signature) = signed_archive(&build, b"fixture", Some(invalid));
        assert!(
            install
                .prepare(zip.as_slice(), &signature, &key, None, None)
                .is_err()
        );
        assert_eq!(install.status().unwrap().state, Phase::Failed);
        assert!(
            fs::read_dir(root.path().join("versions"))
                .unwrap()
                .next()
                .is_none()
        );
        assert!(!root.path().join("escaped").exists());
    }
    let (zip, signature) = signed_archive_with_metadata(
        &build,
        b"fixture",
        None,
        &[],
        Some("2026-02-30T08:00:00Z"),
        None,
    );
    assert!(
        install
            .prepare(zip.as_slice(), &signature, &key, None, None)
            .is_err()
    );
    assert!(
        fs::read_dir(root.path().join("versions"))
            .unwrap()
            .next()
            .is_none()
    );
}

#[test]
fn signed_release_expiration_is_checked_before_publishing_any_files() {
    let root = tempfile::tempdir().unwrap();
    let install = ReleaseInstall::open(root.path()).unwrap();
    let candidate = build("3.0.1", 'b');
    let key = signing_key().verifying_key().to_bytes();
    let built = Some("2000-01-01T00:00:00Z");
    for (deadline, reason) in [
        ("2000-01-02T00:00:00Z", "release_archive_expired"),
        ("2000-01-01T00:00:00Z", "prepare_failed"),
        ("2026-02-30T08:00:00Z", "prepare_failed"),
    ] {
        let (zip, signature) =
            signed_archive_with_metadata(&candidate, b"fixture", None, &[], built, Some(deadline));
        let error = install
            .prepare(zip.as_slice(), &signature, &key, None, Some(&candidate))
            .unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::InvalidData);
        let status = install.status().unwrap();
        assert_eq!(status.state, Phase::Failed);
        assert_eq!(status.last_failure_reason.as_deref(), Some(reason));
        assert!(install.current().unwrap().is_none());
        assert!(
            fs::read_dir(root.path().join("versions"))
                .unwrap()
                .next()
                .is_none()
        );
    }

    let (zip, signature) = signed_archive_with_metadata(
        &candidate,
        b"fixture",
        None,
        &[],
        built,
        Some("9999-12-31T23:59:59Z"),
    );
    assert_eq!(
        install
            .prepare(zip.as_slice(), &signature, &key, None, Some(&candidate))
            .unwrap(),
        PrepareOutcome::Staged,
    );
}

#[cfg(unix)]
#[test]
fn candidate_that_expires_while_staged_leaves_the_committed_build_unchanged() {
    use chrono::{DateTime, SecondsFormat, Utc};
    use std::time::{Duration, SystemTime};

    let root = tempfile::tempdir().unwrap();
    let install = ReleaseInstall::open(root.path()).unwrap();
    let active = build("3.0.0", 'a');
    let candidate = build("3.0.1", 'b');
    let server = b"#!/bin/sh\nexit 0\n";
    stage(&install, &active, server);
    assert_eq!(
        install.activate_pending().unwrap(),
        ActivationOutcome::Committed
    );
    let current_pointer = fs::read(root.path().join("current.json")).unwrap();

    let cutoff = SystemTime::now() + Duration::from_secs(5);
    let deadline = DateTime::<Utc>::from(cutoff).to_rfc3339_opts(SecondsFormat::Secs, true);
    let (zip, signature) =
        signed_archive_with_metadata(&candidate, server, None, &[], None, Some(&deadline));
    let key = signing_key().verifying_key().to_bytes();
    assert_eq!(
        install
            .prepare(zip.as_slice(), &signature, &key, None, Some(&candidate))
            .unwrap(),
        PrepareOutcome::Staged,
    );

    std::thread::sleep(cutoff.duration_since(SystemTime::now()).unwrap_or_default());
    assert_eq!(
        install.activate_pending().unwrap(),
        ActivationOutcome::RolledBack
    );
    assert_eq!(install.current().unwrap(), Some(active));
    assert_eq!(
        fs::read(root.path().join("current.json")).unwrap(),
        current_pointer
    );
    assert!(install.previous().unwrap().is_none());
    let status = install.status().unwrap();
    assert_eq!(status.state, Phase::Failed);
    assert_eq!(
        status.last_failure_reason.as_deref(),
        Some("release_archive_expired")
    );
    assert_eq!(install.launch(&["--health-check"], || false).unwrap(), 0);
}

#[cfg(unix)]
#[test]
fn registered_service_switches_from_legacy_layout_and_rolls_back_bad_product() {
    let root = tempfile::tempdir().unwrap();
    let install = ReleaseInstall::open(root.path()).unwrap();
    let old = build("3.0.0", 'a');
    let product = build("3.0.1", 'b');
    let healthy = b"#!/bin/sh\nexit 0\n";
    let unhealthy = b"#!/bin/sh\nexit 1\n";
    let key = signing_key().verifying_key().to_bytes();

    stage(&install, &old, healthy);
    assert_eq!(
        install.activate_pending().unwrap(),
        ActivationOutcome::Committed
    );
    for (server, layout, expected) in [
        (unhealthy.as_slice(), "mixed-layout", None),
        (
            unhealthy.as_slice(),
            "product-layout",
            Some(ActivationOutcome::RolledBack),
        ),
        (
            healthy.as_slice(),
            "product-layout",
            Some(ActivationOutcome::Committed),
        ),
    ] {
        let candidate = if server == healthy {
            product.clone()
        } else {
            build("3.0.1", 'c')
        };
        let (archive, signature) = signed_archive(&candidate, server, Some(layout));
        let result = install.prepare(archive.as_slice(), &signature, &key, None, Some(&candidate));
        if let Some(expected) = expected {
            assert_eq!(result.unwrap(), PrepareOutcome::Staged);
            assert_eq!(install.activate_pending().unwrap(), expected);
            assert_eq!(
                install
                    .launch_registered_service(&["--health-check"], || false)
                    .unwrap(),
                0
            );
        } else {
            assert!(result.is_err());
        }
        let active = if server == healthy { &candidate } else { &old };
        assert_eq!(install.current().unwrap().as_ref(), Some(active));
    }
    assert_eq!(install.previous().unwrap(), Some(old));
}

#[cfg(unix)]
#[test]
fn launcher_commits_healthy_release_and_rolls_back_unhealthy_release() {
    let root = tempfile::tempdir().unwrap();
    let install = ReleaseInstall::open(root.path()).unwrap();
    let old = build("3.0.0", 'a');
    let current = build("3.0.1", 'b');
    let bad = build("3.0.2", 'c');

    stage_with_time(
        &install,
        &old,
        b"#!/bin/sh\nexit 0\n",
        Some("2026-11-20T10:00:00Z"),
    );
    assert_eq!(
        install.activate_pending().unwrap(),
        ActivationOutcome::Committed
    );
    stage_with_time(
        &install,
        &current,
        b"#!/bin/sh\nexit 0\n",
        Some("2026-11-24T08:00:00Z"),
    );
    assert_eq!(
        install.activate_pending().unwrap(),
        ActivationOutcome::Committed
    );
    assert_eq!(install.current().unwrap(), Some(current.clone()));
    assert_eq!(install.previous().unwrap(), Some(old.clone()));
    let committed: serde_json::Value =
        serde_json::from_slice(&fs::read(root.path().join("current.json")).unwrap()).unwrap();
    let earlier = fs::read(root.path().join("previous.json")).unwrap();
    assert_eq!(committed["buildTime"], "2026-11-24T08:00:00Z");
    assert_eq!(committed["previousVersion"], old.version);
    assert_eq!(committed["previousCommitId"], old.commit_id);
    assert_eq!(committed["previousBuildTime"], "2026-11-20T10:00:00Z");
    assert_eq!(committed["generation"], 2);
    assert!(
        chrono::DateTime::parse_from_rfc3339(committed["committedAt"].as_str().unwrap()).is_ok()
    );

    // The commit is durable even if the launcher stopped before clearing a v1 checkpoint.
    fs::write(
        root.path().join("updates/update-checkpoint.json"),
        serde_json::to_vec(&json!({
            "generation": 2,
            "activation": {
                "candidate": current, "previous": old, "prior_rollback": null
            }
        }))
        .unwrap(),
    )
    .unwrap();
    fs::write(root.path().join("current.json"), b"{").unwrap();
    assert_eq!(
        install.activate_pending().unwrap(),
        ActivationOutcome::Unchanged
    );
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(
            &fs::read(root.path().join("current.json")).unwrap()
        )
        .unwrap(),
        committed
    );

    stage(&install, &bad, b"#!/bin/sh\nexit 1\n");
    assert_eq!(
        install.activate_pending().unwrap(),
        ActivationOutcome::RolledBack
    );
    assert_eq!(install.current().unwrap(), Some(current.clone()));
    assert_eq!(install.previous().unwrap(), Some(old));
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(
            &fs::read(root.path().join("current.json")).unwrap()
        )
        .unwrap(),
        committed
    );
    assert_eq!(
        fs::read(root.path().join("previous.json")).unwrap(),
        earlier
    );
    assert_eq!(
        install.status().unwrap().last_failure_reason.as_deref(),
        Some("candidate_health_check_failed")
    );
    assert!(
        !root
            .path()
            .join("versions")
            .join(&bad.version)
            .join(&bad.commit_id)
            .exists()
    );

    let (zip, signature) = signed_archive(&current, b"#!/bin/sh\nexit 0\n", None);
    assert_eq!(
        install
            .prepare(
                zip.as_slice(),
                &signature,
                &signing_key().verifying_key().to_bytes(),
                None,
                None
            )
            .unwrap(),
        PrepareOutcome::NoUpdateNeeded
    );
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn first_install_publishes_a_healthy_build_and_keeps_an_existing_root() {
    let work = tempfile::tempdir().unwrap();
    let root = work.path().join("Product Files");
    let build = build("3.0.1", 'b');
    let key = signing_key().verifying_key().to_bytes();
    let tools = ["codeagent-launcher", "codeagent-updater"];
    let server = format!(
        "#!/bin/sh\n[ \"$1\" = '--health-check' ] || [ \"$CODEAGENT_RELEASE_PUBLIC_KEY\" = '{}' ]\n",
        hex::encode(key)
    );
    let (zip, signature) = signed_archive_with_metadata(
        &build,
        server.as_bytes(),
        None,
        &tools,
        Some("2026-11-24T08:00:00Z"),
        None,
    );
    assert_eq!(
        ReleaseInstall::install(&root, zip.as_slice(), &signature, &key, None).unwrap(),
        build,
    );
    let install = ReleaseInstall::open(&root).unwrap();
    assert_eq!(install.current().unwrap().as_ref(), Some(&build));
    let pointer: serde_json::Value =
        serde_json::from_slice(&fs::read(root.join("current.json")).unwrap()).unwrap();
    assert_eq!(pointer["buildTime"], "2026-11-24T08:00:00Z");
    assert_eq!(pointer["generation"], 1);
    assert_eq!(pointer["previousVersion"], serde_json::Value::Null);
    assert!(chrono::DateTime::parse_from_rfc3339(pointer["committedAt"].as_str().unwrap()).is_ok());
    let published_version = root
        .canonicalize()
        .unwrap()
        .join("versions")
        .join(&build.version)
        .join(&build.commit_id);
    assert_eq!(
        std::path::Path::new(pointer["path"].as_str().unwrap()),
        published_version
    );
    assert!(published_version.join("install.complete").is_file());
    assert_eq!(install.status().unwrap().state, Phase::Committed);
    let journal: serde_json::Value =
        serde_json::from_slice(&fs::read(root.join("updates/update-state.json")).unwrap()).unwrap();
    assert_eq!(journal["state"], "COMMITTED");
    assert_eq!(journal["confirmed_version"], build.version);
    assert_eq!(journal["confirmed_commit_id"], build.commit_id);
    assert_eq!(journal["confirmed_build_time"], pointer["buildTime"]);
    assert_eq!(journal["staging_path"], serde_json::Value::Null);
    assert_eq!(journal.as_object().unwrap().len(), 18);
    let result = std::process::Command::new(env!("CARGO_BIN_EXE_codeagent-updater"))
        .args(["status", "--root"])
        .arg(&root)
        .output()
        .unwrap();
    assert!(result.status.success());
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&result.stdout).unwrap(),
        journal
    );
    assert_eq!(install.diagnose().unwrap()["status"], journal);
    for tool in tools {
        assert!(root.join("bin").join(tool).is_file());
    }
    assert_eq!(install.launch(&["--test-start"], || false).unwrap(), 0);
    let data = work.path().join("service data");
    {
        let binding = install.lock_service_binding().unwrap();
        binding.bind(&data).unwrap();
    }
    assert!(
        install
            .launch_registered_service(&["--data-dir", "wrong-data"], || false)
            .is_err()
    );
    assert_eq!(
        install
            .launch_registered_service(&["--data-dir", data.to_str().unwrap()], || false)
            .unwrap(),
        0
    );
    let sentinel = root.join("user-file");
    fs::write(&sentinel, b"preserved").unwrap();
    assert_eq!(
        ReleaseInstall::install(&root, zip.as_slice(), &signature, &key, None)
            .unwrap_err()
            .kind(),
        std::io::ErrorKind::AlreadyExists,
    );
    assert_eq!(fs::read(sentinel).unwrap(), b"preserved");
    assert!(fs::read_dir(work.path()).unwrap().all(|entry| {
        !entry
            .unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with(".codeagent-install-")
    }));
}

#[test]
fn first_install_does_not_publish_an_incomplete_or_unhealthy_build() {
    let work = tempfile::tempdir().unwrap();
    let root = work.path().join("release");
    let build = build("3.0.1", 'b');
    let key = signing_key().verifying_key().to_bytes();
    let unhealthy = b"#!/bin/sh\nexit 1\n";
    for tools in [&[][..], &["codeagent-launcher", "codeagent-updater"][..]] {
        let (zip, signature) = signed_archive_with_tools(&build, unhealthy, None, tools);
        assert!(ReleaseInstall::install(&root, zip.as_slice(), &signature, &key, None).is_err());
        assert!(!root.exists());
    }
    assert!(fs::read_dir(work.path()).unwrap().all(|entry| {
        !entry
            .unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with(".codeagent-install-")
    }));
}

#[cfg(unix)]
#[test]
fn flat_staged_update_survives_an_interrupted_journal_write_and_external_reset() {
    let work = tempfile::tempdir().unwrap();
    let root = work.path().join("release");
    let old = build("3.0.0", 'a');
    let candidate = build("3.0.1", 'b');
    let ready = b"#!/bin/sh\nexit 0\n";
    let tools = ["codeagent-launcher", "codeagent-updater"];
    let (zip, signature) = signed_archive_with_tools(&old, ready, None, &tools);
    ReleaseInstall::install(
        &root,
        zip.as_slice(),
        &signature,
        &signing_key().verifying_key().to_bytes(),
        None,
    )
    .unwrap();
    let install = ReleaseInstall::open(&root).unwrap();
    stage(&install, &candidate, ready);

    let journal = root.join("updates/update-state.json");
    let staged_bytes = fs::read(&journal).unwrap();
    let staged: serde_json::Value = serde_json::from_slice(&staged_bytes).unwrap();
    let version_dir = root
        .canonicalize()
        .unwrap()
        .join("versions")
        .join(&candidate.version)
        .join(&candidate.commit_id);
    assert_eq!(staged["state"], "STAGED");
    assert_eq!(staged["candidate_commit_id"], candidate.commit_id);
    assert_eq!(staged["candidate_version"], candidate.version);
    assert_eq!(staged["candidate_package_type"], native_package_type());
    assert_eq!(staged["staging_path"], json!(version_dir));
    assert!(staged["ready_at"].is_u64());
    let lock = root.join("updates/update.lock");
    assert!(!lock.exists());
    fs::write(&lock, b"").unwrap();
    assert_eq!(
        install.activate_pending().unwrap_err().kind(),
        std::io::ErrorKind::InvalidData
    );
    assert_eq!(fs::read(&lock).unwrap(), b"");
    fs::remove_file(&lock).unwrap();
    let marker = version_dir.join("install.complete");
    fs::remove_file(&marker).unwrap();
    assert_eq!(
        install.activate_pending().unwrap(),
        ActivationOutcome::RolledBack
    );

    // Losing power between the private and public writes leaves the older public record.
    fs::write(&journal, &staged_bytes).unwrap();
    fs::write(&marker, b"ok").unwrap();
    assert_eq!(install.status().unwrap().state, Phase::Staged);
    assert_eq!(
        install.activate_pending().unwrap(),
        ActivationOutcome::Committed
    );
    assert_eq!(install.current().unwrap(), Some(candidate.clone()));
    assert_eq!(install.previous().unwrap(), Some(old));

    let unhealthy = build("3.0.2", 'c');
    stage(&install, &unhealthy, b"#!/bin/sh\nexit 1\n");
    assert_eq!(
        install.activate_pending().unwrap(),
        ActivationOutcome::RolledBack
    );
    let mut reset: serde_json::Value =
        serde_json::from_slice(&fs::read(&journal).unwrap()).unwrap();
    let generation = reset["generation"].as_u64().unwrap();
    assert_eq!(reset["failure_count"], 1);
    reset["state"] = json!("IDLE");
    for field in [
        "candidate_version",
        "candidate_commit_id",
        "ready_at",
        "candidate_package_type",
    ] {
        reset[field] = serde_json::Value::Null;
    }
    fs::write(&journal, serde_json::to_vec_pretty(&reset).unwrap()).unwrap();
    assert_eq!(install.status().unwrap().state, Phase::Idle);
    assert_eq!(install.status().unwrap().failure_count, 1);
    assert_eq!(
        install.activate_pending().unwrap(),
        ActivationOutcome::Unchanged
    );
    assert_eq!(install.current().unwrap(), Some(candidate.clone()));
    stage(&install, &unhealthy, ready);
    let next = install.status().unwrap();
    assert_eq!(next.state, Phase::Staged);
    assert_eq!(next.generation, generation + 1);
    assert_eq!(next.failure_count, 1);

    // The same generation and a complete directory do not establish who staged a release.
    let forged = build("3.0.2", 'd');
    let forged_dir = root
        .join("versions")
        .join(&forged.version)
        .join(&forged.commit_id);
    put_existing_version(&forged_dir, ready);
    let mut edited: serde_json::Value =
        serde_json::from_slice(&fs::read(&journal).unwrap()).unwrap();
    edited["candidate_commit_id"] = json!(forged.commit_id);
    edited["staging_path"] = json!(forged_dir);
    fs::write(&journal, serde_json::to_vec(&edited).unwrap()).unwrap();
    assert_eq!(
        install.activate_pending().unwrap(),
        ActivationOutcome::Unchanged
    );
    assert_eq!(install.current().unwrap(), Some(candidate));
    let refused = install.status().unwrap();
    assert_eq!(refused.state, Phase::Failed);
    assert_eq!(refused.failure_count, 2);
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn product_uninstall_removes_only_an_idle_owned_release_root_and_can_be_retried() {
    let work = tempfile::tempdir().unwrap();
    let root = work.path().join("release");
    let data = work.path().join("retained data");
    fs::create_dir(&data).unwrap();
    let data_file = data.join("workspaces.sqlite");
    fs::write(&data_file, b"user data").unwrap();
    let build = build("3.0.1", 'b');
    let key = signing_key().verifying_key().to_bytes();
    let (zip, signature) = signed_archive_with_tools(
        &build,
        b"#!/bin/sh\nexit 0\n",
        None,
        &["codeagent-launcher", "codeagent-updater"],
    );

    assert!(ReleaseInstall::uninstall(&data).is_err());
    ReleaseInstall::install(&root, zip.as_slice(), &signature, &key, None).unwrap();
    let extra = root.join("user-file");
    fs::write(&extra, b"unmanaged").unwrap();
    assert!(ReleaseInstall::uninstall(&root).is_err());
    assert_eq!(fs::read(&extra).unwrap(), b"unmanaged");
    fs::remove_file(extra).unwrap();

    for lock in ["update.lock", "launcher.lock"] {
        let held = fs::File::create(root.join("updates").join(lock)).unwrap();
        held.try_lock().unwrap();
        assert_eq!(
            ReleaseInstall::uninstall(&root).unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
        assert!(root.join("current.json").is_file());
        assert!(!root.join("uninstall.pending").exists());
        held.unlock().unwrap();
        drop(held);
        fs::remove_file(root.join("updates").join(lock)).unwrap();
    }

    assert_eq!(
        ReleaseInstall::uninstall(&root).unwrap(),
        UninstallOutcome::Removed
    );
    assert!(!root.exists());
    assert!(ReleaseInstall::open_existing(&root).is_err());
    assert!(!root.exists());
    assert_eq!(
        ReleaseInstall::uninstall(&root).unwrap(),
        UninstallOutcome::NotInstalled
    );
    assert_eq!(fs::read(data_file).unwrap(), b"user data");
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn product_uninstall_uses_the_bound_native_service_and_retains_it_when_unregistration_fails() {
    let work = tempfile::tempdir().unwrap();
    let root = work.path().join("release");
    let data = work.path().join("data");
    fs::create_dir(&data).unwrap();
    let build = build("3.0.1", 'b');
    let key = signing_key().verifying_key().to_bytes();
    let server = br#"#!/bin/sh
if [ "$1" = --health-check ]; then exit 0; fi
if [ "$1" = service-uninstall ] && [ "$2" = --release-root ] && [ "$4" = --data-dir ]; then
  printf '%s' "$3" > "$5/unregister-invoked"
fi
exit 1
"#;
    let (zip, signature) = signed_archive_with_tools(
        &build,
        server,
        None,
        &["codeagent-launcher", "codeagent-updater"],
    );
    ReleaseInstall::install(&root, zip.as_slice(), &signature, &key, None).unwrap();
    let install = ReleaseInstall::open_managed(&root).unwrap();
    {
        let binding = install.lock_service_binding().unwrap();
        binding.bind(&data).unwrap();
        assert!(binding.bind(&work.path().join("another data")).is_err());
    }
    assert!(ReleaseInstall::uninstall(&root).is_err());
    assert_eq!(
        fs::read_to_string(data.join("unregister-invoked")).unwrap(),
        root.canonicalize().unwrap().to_str().unwrap()
    );
    let binding = install.lock_service_binding().unwrap();
    assert_eq!(
        binding.data_directory().unwrap().as_deref(),
        Some(data.as_path())
    );
    assert!(root.join("current.json").is_file());
    assert!(!root.join("uninstall.pending").exists());
}

#[cfg(unix)]
#[test]
fn next_launcher_restores_old_pointer_after_interrupted_switch() {
    let root = tempfile::tempdir().unwrap();
    let install = ReleaseInstall::open(root.path()).unwrap();
    let old = build("3.0.0", 'a');
    let candidate = build("3.0.1", 'b');
    stage(&install, &old, b"#!/bin/sh\nexit 0\n");
    install.activate_pending().unwrap();
    stage(&install, &candidate, b"#!/bin/sh\nexit 0\n");
    let state_file = root.path().join("updates/update-state.json");
    let mut state: serde_json::Value =
        serde_json::from_slice(&fs::read(&state_file).unwrap()).unwrap();
    state["state"] = json!("SWITCHING");
    state["previous"] = json!(old);
    fs::write(state_file, serde_json::to_vec(&state).unwrap()).unwrap();
    fs::write(
        root.path().join("current.json"),
        serde_json::to_vec(&candidate).unwrap(),
    )
    .unwrap();
    let install = ReleaseInstall::open(root.path()).unwrap();
    assert_eq!(
        install.activate_pending().unwrap(),
        ActivationOutcome::RolledBack
    );
    assert_eq!(install.current().unwrap(), Some(old));
    assert_eq!(install.status().unwrap().failure_count, 1);
    assert_eq!(
        install.activate_pending().unwrap(),
        ActivationOutcome::Unchanged
    );
}

#[test]
fn busy_update_does_not_overwrite_the_active_transaction() {
    let root = tempfile::tempdir().unwrap();
    let install = ReleaseInstall::open(root.path()).unwrap();
    let lock_path = root.path().join("updates/update.lock");
    let lease = update_lease(std::process::id(), "codeagent-updater", 601, "0.1.0");
    fs::write(&lock_path, &lease).unwrap();
    let lock = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&lock_path)
        .unwrap();
    lock.try_lock().unwrap();
    let (zip, signature) = signed_archive(&build("3.0.1", 'b'), b"fixture", None);
    let result = install.prepare(
        zip.as_slice(),
        &signature,
        &signing_key().verifying_key().to_bytes(),
        None,
        None,
    );
    assert_eq!(result.unwrap_err().kind(), std::io::ErrorKind::WouldBlock);
    assert_eq!(install.status().unwrap().state, Phase::Idle);
    lock.unlock().unwrap();
    assert_eq!(fs::read(&lock_path).unwrap(), lease);
}

#[test]
fn earlier_native_lock_remains_on_the_same_file_during_new_prepares() {
    let root = tempfile::tempdir().unwrap();
    let install = ReleaseInstall::open(root.path()).unwrap();
    fs::write(
        root.path().join("updates/update-checkpoint.json"),
        br#"{"generation":9,"activation":null}"#,
    )
    .unwrap();
    let lock_path = root.path().join("updates/update.lock");
    let earlier_lock = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .open(&lock_path)
        .unwrap();
    let candidate = build("3.0.1", 'b');
    let (zip, signature) = signed_archive(&candidate, b"fixture", None);
    let key = signing_key().verifying_key().to_bytes();
    assert_eq!(
        install
            .prepare(zip.as_slice(), &signature, &key, None, None)
            .unwrap(),
        PrepareOutcome::Staged
    );
    assert_eq!(install.status().unwrap().generation, 10);
    assert_eq!(fs::read(&lock_path).unwrap(), b"");
    earlier_lock.try_lock().unwrap();
    assert_eq!(
        install
            .prepare(zip.as_slice(), &signature, &key, None, None)
            .unwrap_err()
            .kind(),
        std::io::ErrorKind::WouldBlock
    );
    earlier_lock.unlock().unwrap();
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn dropping_a_release_lock_releases_it_before_an_inheriting_child_execs() {
    use std::{
        io::Read,
        os::unix::{net::UnixStream, process::CommandExt},
        process::Command,
        thread,
        time::Duration,
    };

    let root = tempfile::tempdir().unwrap();
    let install = ReleaseInstall::open(root.path()).unwrap();
    let stopping = install.begin_service_stop().unwrap();
    let (mut control, child) = UnixStream::pair().unwrap();
    let timeout = Some(Duration::from_secs(5));
    control.set_read_timeout(timeout).unwrap();
    child.set_read_timeout(timeout).unwrap();
    let worker = thread::spawn(move || {
        let mut command = Command::new("/usr/bin/true");
        // Park between fork and exec using only async-signal-safe I/O.
        unsafe {
            command.pre_exec(move || {
                rustix::io::write(&child, b"r")?;
                rustix::io::read(&child, &mut [0u8; 1])?;
                Ok(())
            });
        }
        command.status()
    });
    control.read_exact(&mut [0u8; 1]).unwrap();
    let while_held = install.begin_service_stop();
    drop(stopping);
    let after_release = install.begin_service_stop();
    control.write_all(b"r").unwrap();
    assert!(worker.join().unwrap().unwrap().success());
    assert!(matches!(
        while_held,
        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock
    ));
    assert!(
        after_release.is_ok(),
        "a child preparing to exec still holds the released lock: {:?}",
        after_release.err()
    );
}

#[test]
fn live_and_damaged_update_locks_are_preserved() {
    let root = tempfile::tempdir().unwrap();
    let install = ReleaseInstall::open(root.path()).unwrap();
    let lock = root.path().join("updates/update.lock");
    let executable = std::env::current_exe().unwrap();
    let process_name = executable.file_name().unwrap().to_str().unwrap();
    let lease = update_lease(std::process::id(), process_name, 0, "1.2605.04.01");
    let candidate = build("3.0.1", 'b');
    let (zip, signature) = signed_archive(&candidate, b"unused", None);
    let key = signing_key().verifying_key().to_bytes();
    for (bytes, expected) in [
        (lease.as_slice(), std::io::ErrorKind::WouldBlock),
        (b"partial JSON".as_slice(), std::io::ErrorKind::InvalidData),
        (b"".as_slice(), std::io::ErrorKind::InvalidData),
    ] {
        fs::write(&lock, bytes).unwrap();
        assert_eq!(
            install
                .prepare(zip.as_slice(), &signature, &key, None, None)
                .unwrap_err()
                .kind(),
            expected
        );
        assert_eq!(fs::read(&lock).unwrap(), bytes);
        assert_eq!(install.status().unwrap().state, Phase::Idle);
    }
}

#[test]
fn expired_dead_and_reused_pid_update_leases_are_reclaimed() {
    use std::process::{Command, Stdio};

    let updater = env!("CARGO_BIN_EXE_codeagent-updater");
    let mut departed = Command::new(updater)
        .arg("--help")
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    let departed_pid = departed.id();
    assert!(departed.wait().unwrap().success());
    let executable = std::env::current_exe().unwrap();
    let process_name = executable.file_name().unwrap().to_str().unwrap();
    let key = signing_key().verifying_key().to_bytes();
    let candidate = build("3.0.1", 'b');
    let (zip, signature) = signed_archive(&candidate, b"fixture", None);
    for lease in [
        update_lease(std::process::id(), process_name, 601, "1.2605.04.01"),
        update_lease(departed_pid, "codeagent-updater", 0, "0.1.0"),
        update_lease(
            std::process::id(),
            "different-codeagent-process",
            0,
            "0.1.0",
        ),
    ] {
        let root = tempfile::tempdir().unwrap();
        let install = ReleaseInstall::open(root.path()).unwrap();
        let lock = root.path().join("updates/update.lock");
        fs::write(&lock, lease).unwrap();
        assert_eq!(
            install
                .prepare(zip.as_slice(), &signature, &key, None, Some(&candidate))
                .unwrap(),
            PrepareOutcome::Staged
        );
        assert!(!lock.exists());
        assert_eq!(
            install.status().unwrap().candidate.as_ref(),
            Some(&candidate)
        );
    }
}

fn update_lease(pid: u32, process_name: &str, age_seconds: u64, version: &str) -> Vec<u8> {
    let time = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    serde_json::to_vec(&json!({
        "pid": pid, "process_name": process_name,
        "timestamp": time - age_seconds, "version": version
    }))
    .unwrap()
}

#[test]
fn stale_worker_cannot_reuse_a_generation_after_journal_repair() {
    let root = tempfile::tempdir().unwrap();
    let install = ReleaseInstall::open(root.path()).unwrap();
    let old = build("3.0.0", 'a');
    let (old_zip, signature) = signed_archive(&old, b"old", None);
    let key = signing_key().verifying_key().to_bytes();
    install
        .prepare(old_zip.as_slice(), &signature, &key, None, None)
        .unwrap();
    let previous_generation = install.status().unwrap().generation;
    let journal = root.path().join("updates/update-state.json");
    fs::write(&journal, b"{").unwrap();
    let next = build("3.0.1", 'b');
    let (next_zip, next_signature) = signed_archive(&next, b"new", None);
    install
        .prepare(next_zip.as_slice(), &next_signature, &key, None, None)
        .unwrap();
    assert_eq!(
        install.status().unwrap().generation,
        previous_generation + 1
    );

    let mut stale = serde_json::to_value(install.status().unwrap()).unwrap();
    stale["state"] = json!("DOWNLOADING");
    stale["generation"] = json!(previous_generation);
    fs::write(&journal, serde_json::to_vec(&stale).unwrap()).unwrap();
    let downloads = root
        .path()
        .canonicalize()
        .unwrap()
        .join("updates/downloads");
    fs::create_dir(&downloads).unwrap();
    let archive = downloads.join("stale.zip");
    fs::write(&archive, &old_zip).unwrap();
    let task = downloads.join("stale.task.json");
    fs::write(
        &task,
        serde_json::to_vec(&UpdateTask {
            generation: previous_generation,
            local_path: archive,
            signature: hex::encode(signature),
            public_key: hex::encode(key),
            sha256: hex::encode(Sha256::digest(&old_zip)),
            target: ReleaseSelection {
                candidate_commit_id: Some(old.commit_id),
                candidate_version: old.version,
            },
        })
        .unwrap(),
    )
    .unwrap();
    let held = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .open(root.path().join("updates/update.lock"))
        .unwrap();
    held.try_lock().unwrap();
    assert_eq!(
        install.prepare_task(&task).unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
    assert!(task.is_file());
    held.unlock().unwrap();
    drop(held);
    fs::remove_file(root.path().join("updates/update.lock")).unwrap();
    assert_eq!(
        install.prepare_task(&task).unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
    assert!(!task.exists());
}

#[cfg(unix)]
#[test]
fn stale_staged_journal_cannot_activate_after_the_generation_checkpoint_is_written() {
    let root = tempfile::tempdir().unwrap();
    let install = ReleaseInstall::open(root.path()).unwrap();
    let key = signing_key().verifying_key().to_bytes();
    let previous = build("1.0.0", 'a');
    let current = build("2.0.0", 'b');
    for installed in [&previous, &current] {
        let (archive, signature) = signed_archive(installed, b"#!/bin/sh\nexit 0\n", None);
        install
            .prepare(archive.as_slice(), &signature, &key, None, None)
            .unwrap();
        assert_eq!(
            install.activate_pending().unwrap(),
            ActivationOutcome::Committed
        );
    }
    let replaced = build("3.0.0", 'c');
    let (archive, signature) = signed_archive(&replaced, b"#!/bin/sh\nexit 0\n", None);
    install
        .prepare(archive.as_slice(), &signature, &key, None, None)
        .unwrap();
    let generation = install.status().unwrap().generation + 1;
    let journal = root.path().join("updates/update-state.json");
    let old_journal = fs::read(&journal).unwrap();
    let restart = root.path().join("updates/restart.json");
    fs::write(
        &restart,
        serde_json::to_vec(&json!({"generation": generation - 1})).unwrap(),
    )
    .unwrap();

    // The updater can exit after reserving the generation but before replacing STAGED.
    fs::write(
        root.path().join("updates/update-checkpoint.json"),
        serde_json::to_vec(&json!({"generation": generation, "activation": null})).unwrap(),
    )
    .unwrap();
    let observed = install.status().unwrap();
    assert_eq!(observed.state, Phase::Failed);
    assert_eq!(observed.generation, generation);
    assert_eq!(
        observed.last_failure_reason.as_deref(),
        Some("stale_staged_generation")
    );
    assert_eq!(fs::read(&journal).unwrap(), old_journal);

    assert_eq!(install.launch(&["--health-check"], || false).unwrap(), 0);
    assert!(!restart.exists());
    assert_eq!(install.current().unwrap(), Some(current));
    assert_eq!(install.previous().unwrap(), Some(previous));
    let recovered = install.status().unwrap();
    assert_eq!(recovered.state, Phase::Failed);
    assert_eq!(recovered.generation, generation);
    assert_eq!(recovered.failure_count, 1);
}

#[cfg(unix)]
#[test]
fn damaged_journal_is_read_only_until_recovery_and_preserves_generation() {
    let root = tempfile::tempdir().unwrap();
    let install = ReleaseInstall::open(root.path()).unwrap();
    let first = build("3.0.0", 'a');
    stage(&install, &first, b"#!/bin/sh\nexit 0\n");
    assert_eq!(
        install.activate_pending().unwrap(),
        ActivationOutcome::Committed
    );
    let generation = install.status().unwrap().generation;

    let journal = root.path().join("updates/update-state.json");
    let damaged = b"{\"state\": \"SWITCHING\",";
    fs::write(&journal, damaged).unwrap();
    let report = install.diagnose().unwrap();
    assert_eq!(report["status"]["state"], "IDLE");
    assert_eq!(report["status"]["generation"], generation);
    assert_eq!(
        report["status"]["last_failure_reason"],
        "update_state_corrupted"
    );
    assert_eq!(fs::read(&journal).unwrap(), damaged);

    assert_eq!(
        install.activate_pending().unwrap(),
        ActivationOutcome::Unchanged
    );
    let repaired = install.status().unwrap();
    assert_eq!(repaired.state, Phase::Idle);
    assert_eq!(repaired.confirmed, Some(first.clone()));
    assert_eq!(repaired.generation, generation);
    assert_eq!(install.current().unwrap(), Some(first));
    stage(&install, &build("3.0.1", 'b'), b"#!/bin/sh\nexit 0\n");
    assert_eq!(install.status().unwrap().generation, generation + 1);
}

#[cfg(unix)]
#[test]
fn process_death_after_pointer_switch_restores_old_release_even_when_the_journal_is_lost() {
    use std::{
        process::{Command, Stdio},
        thread,
        time::{Duration, Instant},
    };

    let work = tempfile::tempdir().unwrap();
    let root = work.path().join("release");
    let first_build = build("2.9.0", 'c');
    let old = build("3.0.0", 'a');
    let candidate = build("3.0.1", 'b');
    let tools = ["codeagent-launcher", "codeagent-updater"];
    let (zip, signature) = signed_archive_with_metadata(
        &first_build,
        b"#!/bin/sh\nexit 0\n",
        None,
        &tools,
        Some("2026-11-19T10:00:00Z"),
        None,
    );
    ReleaseInstall::install(
        &root,
        zip.as_slice(),
        &signature,
        &signing_key().verifying_key().to_bytes(),
        None,
    )
    .unwrap();
    let install = ReleaseInstall::open(&root).unwrap();
    stage_with_time(
        &install,
        &old,
        b"#!/bin/sh\nexit 0\n",
        Some("2026-11-20T10:00:00Z"),
    );
    assert_eq!(
        install.activate_pending().unwrap(),
        ActivationOutcome::Committed
    );
    let saved_current = fs::read(root.join("current.json")).unwrap();
    let saved_previous = fs::read(root.join("previous.json")).unwrap();
    stage_with_time(
        &install,
        &candidate,
        br#"#!/bin/sh
if [ "$1" != --health-check ]; then exit 73; fi
touch "$FIXTURE_DIR/health-started"
attempt=0
while [ ! -f "$FIXTURE_DIR/release-probe" ] && [ "$attempt" -lt 100 ]; do
  sleep 0.05
  attempt=$((attempt + 1))
done
exit 0
"#,
        Some("2026-11-24T08:00:00Z"),
    );
    let generation = install.status().unwrap().generation;
    let launcher = env!("CARGO_BIN_EXE_codeagent-launcher");
    let lock = root.join("updates/update.lock");
    assert!(!lock.exists());
    let mut first = Command::new(launcher)
        .arg("--root")
        .arg(&root)
        .env("FIXTURE_DIR", work.path())
        .stdin(Stdio::null())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(4);
    while !work.path().join("health-started").exists() && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(20));
    }
    let current_before_stop = install.current();
    let pointer_before_stop: serde_json::Value =
        serde_json::from_slice(&fs::read(root.join("current.json")).unwrap()).unwrap();
    let checkpoint = root.join("updates/update-checkpoint.json");
    let checkpoint_before_stop = fs::read(checkpoint).unwrap();
    let lease_before_stop = fs::read(&lock).unwrap();
    let competing_lock = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&lock);
    first.kill().unwrap();
    first.wait().unwrap();
    fs::write(work.path().join("release-probe"), b"").unwrap();
    assert_eq!(current_before_stop.unwrap(), Some(candidate));
    assert_eq!(pointer_before_stop["buildTime"], "2026-11-24T08:00:00Z");
    assert_eq!(pointer_before_stop["committedAt"], serde_json::Value::Null);
    assert!(work.path().join("health-started").is_file());
    let lease: serde_json::Value = serde_json::from_slice(&lease_before_stop).unwrap();
    assert_eq!(lease["process_name"], "codeagent-launcher");
    assert_eq!(lease["pid"], first.id());
    assert_eq!(lease.as_object().unwrap().len(), 4);
    assert_eq!(
        competing_lock.unwrap_err().kind(),
        std::io::ErrorKind::AlreadyExists
    );
    assert_eq!(fs::read(&lock).unwrap(), lease_before_stop);
    assert!(
        serde_json::from_slice::<serde_json::Value>(&checkpoint_before_stop).unwrap()["activation"]
            .is_object()
    );

    let damaged = root.join("updates/update-state.json");
    fs::write(&damaged, b"{").unwrap();
    fs::write(root.join("updates/restart.json"), b"interrupted restart").unwrap();
    assert!(
        Command::new(launcher)
            .arg("--root")
            .arg(&root)
            .status()
            .unwrap()
            .success()
    );
    assert_eq!(install.current().unwrap(), Some(old.clone()));
    assert_eq!(install.previous().unwrap(), Some(first_build));
    assert_eq!(fs::read(root.join("current.json")).unwrap(), saved_current);
    assert_eq!(
        fs::read(root.join("previous.json")).unwrap(),
        saved_previous
    );
    assert!(!lock.exists());
    assert!(!root.join("updates/restart.json").exists());
    let state = install.status().unwrap();
    assert_eq!(state.state, Phase::Idle);
    assert_eq!(state.generation, generation);
    assert_eq!(state.confirmed, Some(old));
    assert_eq!(
        state.last_failure_reason.as_deref(),
        Some("activation_interrupted_after_state_loss")
    );
    let repaired: serde_json::Value = serde_json::from_slice(&fs::read(damaged).unwrap()).unwrap();
    assert_eq!(repaired["confirmed_version"], "3.0.0");
    assert_eq!(repaired["confirmed_build_time"], "2026-11-20T10:00:00Z");
}

#[cfg(unix)]
#[test]
fn installed_legacy_pointer_can_start_and_serve_as_rollback_without_using_its_path_field() {
    let work = tempfile::tempdir().unwrap();
    let root = work.path().join("relocated-release");
    let install = ReleaseInstall::open(&root).unwrap();
    let old_version = "1.2605.04.01";
    let old = Build {
        version: old_version.into(),
        commit_id: "abc1234".into(),
    };
    let old_version_path = root.join("versions").join(old_version).join(&old.commit_id);
    let external = work.path().join("untrusted");
    put_legacy_core(&external, b"#!/bin/sh\nexit 73\n");
    put_legacy_core(&old_version_path, b"#!/bin/sh\nexit 0\n");
    fs::write(
        root.join("current.json"),
        serde_json::to_vec(&json!({
            "version": old_version, "commitId": "abc1234", "path": external,
            "buildTime": "2026-11-20T10:00:00Z", "generation": 41
        }))
        .unwrap(),
    )
    .unwrap();
    fs::write(
        root.join("updates/update-state.json"),
        serde_json::to_vec(&json!({
            "state": "STAGED", "confirmed_version": old_version, "confirmed_commit_id": "abc1234",
            "candidate_version": "3.2.0", "candidate_commit_id": "def5678",
            "candidate_package_type": "Windows-corefull", "staging_path": external,
            "generation": 41, "failure_count": 2, "updated_at": 1732400400,
        }))
        .unwrap(),
    )
    .unwrap();

    assert!(Build::new(&old.version, &old.commit_id).is_err());
    assert_eq!(install.current().unwrap(), Some(old.clone()));
    assert_eq!(install.launch(&["--start"], || false).unwrap(), 0);
    let state = install.status().unwrap();
    assert_eq!(state.state, Phase::Failed);
    assert_eq!(state.failure_count, 3);
    assert_eq!(state.generation, 41);
    assert_eq!(
        state.last_failure_reason.as_deref(),
        Some("legacy_update_requires_prepare")
    );

    stage(&install, &build("3.2.0", 'b'), b"#!/bin/sh\nexit 1\n");
    assert_eq!(install.status().unwrap().generation, 42);
    assert_eq!(
        install.activate_pending().unwrap(),
        ActivationOutcome::RolledBack
    );
    assert_eq!(install.current().unwrap(), Some(old));
    assert_eq!(install.launch(&["--start"], || false).unwrap(), 0);
    let restored: serde_json::Value =
        serde_json::from_slice(&fs::read(root.join("current.json")).unwrap()).unwrap();
    assert_eq!(restored["buildTime"], "2026-11-20T10:00:00Z");
    assert_eq!(restored["generation"], 41);
    assert_eq!(
        std::path::Path::new(restored["path"].as_str().unwrap()),
        old_version_path.canonicalize().unwrap()
    );
    assert!(external.join("bin/codeagent-core").is_file());
}

#[cfg(unix)]
#[test]
fn legacy_launcher_finds_its_root_and_skips_an_unfinished_version_before_searching_path() {
    use std::process::Command;

    let work = tempfile::tempdir().unwrap();
    let root = work.path().join("Legacy Files");
    let first_path = work.path().join("first");
    let later_path = work.path().join("later");
    let version = root.join("versions/3.1.0/abc1234");
    put_legacy_core(&version, b"#!/bin/sh\nexit 11\n");
    put_executable(&root.join("bin/codeagent-core"), b"#!/bin/sh\nexit 12\n");
    put_executable(&first_path.join("codeagent-core"), b"#!/bin/sh\nexit 13\n");
    put_executable(
        &later_path.join("codeagent-server"),
        b"#!/bin/sh\nexit 14\n",
    );
    fs::write(
        root.join("current.json"),
        br#"{"version":"3.1.0","commitId":"abc1234"}"#,
    )
    .unwrap();
    let launcher = root.join("bin/codeagent-launcher");
    fs::copy(env!("CARGO_BIN_EXE_codeagent-launcher"), &launcher).unwrap();
    let command = || {
        let mut command = Command::new(&launcher);
        command
            .env_remove("CLI_INSTALL_DIR")
            .env_remove("CODEAGENT_RELEASE_ROOT")
            .env(
                "PATH",
                std::env::join_paths([&first_path, &later_path]).unwrap(),
            );
        command
    };
    assert_eq!(command().arg("--").status().unwrap().code(), Some(11));

    fs::remove_file(version.join("install.complete")).unwrap();
    let launch_from_root = || {
        command()
            .arg("--root")
            .arg(&root)
            .arg("--")
            .status()
            .unwrap()
            .code()
    };
    put_executable(&root.join("bin/codeagent"), b"#!/bin/sh\nexit 15\n");
    put_executable(&first_path.join("codeagent"), b"#!/bin/sh\nexit 16\n");
    assert_eq!(launch_from_root(), Some(12));
    fs::remove_file(root.join("bin/codeagent-core")).unwrap();
    assert_eq!(launch_from_root(), Some(15));
    fs::remove_file(root.join("bin/codeagent")).unwrap();
    assert_eq!(launch_from_root(), Some(13));
    fs::remove_file(first_path.join("codeagent-core")).unwrap();
    assert_eq!(launch_from_root(), Some(14));
    fs::remove_file(later_path.join("codeagent-server")).unwrap();
    assert_eq!(launch_from_root(), Some(16));
}

#[cfg(unix)]
#[test]
fn truncated_manifest_does_not_block_the_committed_server_or_rollback() {
    let root = tempfile::tempdir().unwrap();
    let install = ReleaseInstall::open(root.path()).unwrap();
    let active = build("3.0.0", 'a');
    stage(&install, &active, b"#!/bin/sh\nexit 0\n");
    assert_eq!(
        install.activate_pending().unwrap(),
        ActivationOutcome::Committed
    );
    let version = root
        .path()
        .join("versions")
        .join(&active.version)
        .join(&active.commit_id);
    fs::write(version.join("release.json"), b"{").unwrap();
    assert_eq!(install.launch(&["--start"], || false).unwrap(), 0);

    stage(&install, &build("3.0.1", 'b'), b"#!/bin/sh\nexit 1\n");
    assert_eq!(
        install.activate_pending().unwrap(),
        ActivationOutcome::RolledBack
    );
    assert_eq!(install.current().unwrap(), Some(active));
    assert_eq!(install.launch(&["--start"], || false).unwrap(), 0);
}

#[cfg(unix)]
#[test]
fn signed_candidate_cannot_activate_using_the_legacy_executable_name() {
    let root = tempfile::tempdir().unwrap();
    let install = ReleaseInstall::open(root.path()).unwrap();
    let active = build("3.0.0", 'a');
    let candidate = build("3.0.1", 'b');
    stage(&install, &active, b"#!/bin/sh\nexit 0\n");
    assert_eq!(
        install.activate_pending().unwrap(),
        ActivationOutcome::Committed
    );
    stage(&install, &candidate, b"#!/bin/sh\nexit 0\n");

    let bin = root
        .path()
        .join("versions")
        .join(&candidate.version)
        .join(&candidate.commit_id)
        .join("bin");
    fs::rename(bin.join("codeagent-server"), bin.join("codeagent-core")).unwrap();
    assert_eq!(
        install.activate_pending().unwrap(),
        ActivationOutcome::RolledBack
    );
    assert_eq!(install.current().unwrap(), Some(active));
    assert_eq!(
        install.status().unwrap().last_failure_reason.as_deref(),
        Some("incomplete_staged_build")
    );
}

#[cfg(unix)]
#[test]
fn legacy_executable_cannot_link_outside_the_installation() {
    let work = tempfile::tempdir().unwrap();
    let root = work.path().join("release");
    let install = ReleaseInstall::open(&root).unwrap();
    let outside = work.path().join("outside");
    put_executable(&outside, b"#!/bin/sh\nexit 73\n");
    let version = root.join("versions/3.1.0/abc1234");
    fs::create_dir_all(version.join("bin")).unwrap();
    fs::write(version.join("install.complete"), b"ok").unwrap();
    std::os::unix::fs::symlink(&outside, version.join("bin/codeagent-core")).unwrap();
    fs::write(
        root.join("current.json"),
        br#"{"version":"3.1.0","commitId":"abc1234"}"#,
    )
    .unwrap();

    let error = install.launch(&["--start"], || false).unwrap_err();
    assert_eq!(error.kind(), std::io::ErrorKind::InvalidData);
}

#[cfg(unix)]
#[test]
fn legacy_switch_recovery_restores_the_previous_complete_installed_build() {
    let root = tempfile::tempdir().unwrap();
    let install = ReleaseInstall::open(root.path()).unwrap();
    let old = root.path().join("versions/3.1.0/abc1234");
    let new = root.path().join("versions/3.2.0/def5678");
    put_legacy_core(&old, b"#!/bin/sh\nexit 0\n");
    put_existing_version(&new, b"#!/bin/sh\nexit 73\n");
    for (name, version, commit, directory) in [
        ("previous.json", "3.1.0", "abc1234", &old),
        ("current.json", "3.2.0", "def5678", &new),
    ] {
        fs::write(
            root.path().join(name),
            serde_json::to_vec(&json!({
                "version": version, "commitId": commit, "path": directory,
            }))
            .unwrap(),
        )
        .unwrap();
    }
    fs::write(root.path().join("updates/update-state.json"), serde_json::to_vec(&json!({
        "state": "HEALTH_CHECKING", "confirmed_version": "3.1.0", "confirmed_commit_id": "abc1234",
        "previous_version": "3.1.0", "previous_commit_id": "abc1234",
        "candidate_version": "3.2.0", "candidate_commit_id": "def5678",
        "generation": 71, "failure_count": 3, "updated_at": 1732400400,
    })).unwrap()).unwrap();

    assert_eq!(
        install.activate_pending().unwrap(),
        ActivationOutcome::RolledBack
    );
    assert_eq!(install.current().unwrap().unwrap().commit_id, "abc1234");
    assert_eq!(install.launch(&["--start"], || false).unwrap(), 0);
    let state = install.status().unwrap();
    assert_eq!(state.state, Phase::RolledBack);
    assert_eq!(state.generation, 71);
    assert_eq!(state.failure_count, 4);
    assert!(new.is_dir());

    fs::write(root.path().join("updates/update-state.json"), b"{").unwrap();
    assert_eq!(
        install.activate_pending().unwrap(),
        ActivationOutcome::Unchanged
    );
    assert_eq!(install.current().unwrap().unwrap().commit_id, "abc1234");
    assert_eq!(install.launch(&["--start"], || false).unwrap(), 0);
}

#[cfg(unix)]
fn put_existing_version(directory: &std::path::Path, server: &[u8]) {
    put_executable(&directory.join("bin/codeagent-server"), server);
    fs::write(directory.join("install.complete"), b"ok").unwrap();
}

#[cfg(unix)]
fn put_legacy_core(directory: &std::path::Path, server: &[u8]) {
    put_executable(&directory.join("bin/codeagent-core"), server);
    fs::write(directory.join("install.complete"), b"ok").unwrap();
}

#[cfg(unix)]
fn put_executable(executable: &std::path::Path, bytes: &[u8]) {
    use std::os::unix::fs::PermissionsExt;

    fs::create_dir_all(executable.parent().unwrap()).unwrap();
    fs::write(executable, bytes).unwrap();
    fs::set_permissions(executable, fs::Permissions::from_mode(0o755)).unwrap();
}

#[test]
fn managed_stop_blocks_activation_of_a_staged_release() {
    let root = tempfile::tempdir().unwrap();
    let install = ReleaseInstall::open(root.path()).unwrap();
    let candidate = build("3.0.1", 'c');
    let (zip, signature) = signed_archive(&candidate, b"unused", None);
    install
        .prepare(
            zip.as_slice(),
            &signature,
            &signing_key().verifying_key().to_bytes(),
            None,
            None,
        )
        .unwrap();
    let stop = fs::File::create(root.path().join("updates/stop.lock")).unwrap();
    stop.try_lock().unwrap();

    assert_eq!(install.launch(&["--never-start"], || false).unwrap(), 0);
    assert!(install.current().unwrap().is_none());
    assert_eq!(install.status().unwrap().candidate, Some(candidate));
    assert_eq!(install.status().unwrap().state, Phase::Staged);
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn launcher_forwards_sigterm_and_leaves_the_pending_build_for_next_start() {
    use rustix::process::{Pid, Signal, kill_process};
    use std::{
        process::{Child, Command, Stdio},
        thread,
        time::{Duration, Instant},
    };

    struct RunningLauncher(Child);
    impl Drop for RunningLauncher {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    let work = tempfile::tempdir().unwrap();
    let root = work.path().join("install");
    let install = ReleaseInstall::open(&root).unwrap();
    let old = build("3.0.0", 'a');
    let candidate = build("3.0.1", 'b');
    stage(
        &install,
        &old,
        br#"#!/bin/sh
if [ "$1" = --health-check ]; then exit 0; fi
trap 'touch "$FIXTURE_DIR/drained"; exit 0' TERM
touch "$FIXTURE_DIR/listening"
for attempt in $(seq 1 100); do sleep 0.05; done
exit 33
"#,
    );
    install.activate_pending().unwrap();

    let mut launcher = RunningLauncher(
        Command::new(env!("CARGO_BIN_EXE_codeagent-launcher"))
            .args(["--root"])
            .arg(&root)
            .env("FIXTURE_DIR", work.path())
            .stdin(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let deadline = Instant::now() + Duration::from_secs(5);
    while !work.path().join("listening").is_file() {
        assert!(Instant::now() < deadline && launcher.0.try_wait().unwrap().is_none());
        thread::sleep(Duration::from_millis(20));
    }
    stage(&install, &candidate, b"#!/bin/sh\nexit 0\n");
    let generation = install.status().unwrap().generation;
    fs::write(
        root.join("updates/restart.json"),
        serde_json::to_vec(&json!({ "generation": generation })).unwrap(),
    )
    .unwrap();
    kill_process(Pid::from_child(&launcher.0), Signal::TERM).unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if let Some(status) = launcher.0.try_wait().unwrap() {
            assert!(status.success());
            break;
        }
        assert!(Instant::now() < deadline);
        thread::sleep(Duration::from_millis(20));
    }
    assert!(work.path().join("drained").is_file());
    assert_eq!(install.current().unwrap(), Some(old));
    assert_eq!(install.status().unwrap().candidate, Some(candidate));
    assert_eq!(install.status().unwrap().state, Phase::Staged);
}

#[cfg(unix)]
fn stage(install: &ReleaseInstall, build: &Build, server: &[u8]) {
    stage_with_time(install, build, server, None);
}

#[cfg(unix)]
fn stage_with_time(
    install: &ReleaseInstall,
    build: &Build,
    server: &[u8],
    build_time: Option<&str>,
) {
    let (zip, signature) = signed_archive_with_metadata(build, server, None, &[], build_time, None);
    assert_eq!(
        install
            .prepare(
                zip.as_slice(),
                &signature,
                &signing_key().verifying_key().to_bytes(),
                None,
                Some(build)
            )
            .unwrap(),
        PrepareOutcome::Staged
    );
}

fn build(version: &str, commit: char) -> Build {
    Build::new(version, &commit.to_string().repeat(40)).unwrap()
}

fn signing_key() -> SigningKey {
    SigningKey::from_bytes(&[0x41; 32])
}

fn signed_archive(build: &Build, server: &[u8], invalid: Option<&str>) -> (Vec<u8>, [u8; 64]) {
    signed_archive_with_tools(build, server, invalid, &[])
}

fn signed_archive_with_tools(
    build: &Build,
    server: &[u8],
    invalid: Option<&str>,
    tools: &[&str],
) -> (Vec<u8>, [u8; 64]) {
    signed_archive_with_metadata(build, server, invalid, tools, None, None)
}

fn signed_archive_with_metadata(
    build: &Build,
    server: &[u8],
    invalid: Option<&str>,
    tools: &[&str],
    build_time: Option<&str>,
    expires_at: Option<&str>,
) -> (Vec<u8>, [u8; 64]) {
    let (format_version, binaries): (u32, &[&str]) = if invalid == Some("product-layout") {
        (2, &["codeagent"])
    } else if invalid == Some("mixed-layout") {
        (2, &["codeagent", "codeagent-server"])
    } else {
        (
            1,
            &["codeagent-server", "codeagent-client", "codeagent-tui"],
        )
    };
    let metadata = [
        "Cargo.lock",
        "config/default.yaml",
        "config/plugin-trust-roots.json",
        "docs/operations-and-delivery.md",
        "migrations/001_init.sql",
        "proto/codeagent/v1/descriptor.pb",
        "proto/codeagent/v1/descriptor.sha256",
        "proto/codeagent/v1/worker/worker.proto",
        "schemas/codeagent/v1/common/EventEnvelope.schema.json",
    ];
    let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
    let mut files = BTreeMap::new();
    let regular = SimpleFileOptions::default()
        .compression_method(CompressionMethod::Stored)
        .system(System::Unix)
        .unix_permissions(0o644);
    for name in metadata {
        zip.start_file(name, regular).unwrap();
        zip.write_all(b"content").unwrap();
        files.insert(name.to_owned(), hex::encode(Sha256::digest(b"content")));
    }
    for binary in binaries.iter().chain(tools) {
        let name = format!("bin/{binary}{}", std::env::consts::EXE_SUFFIX);
        zip.start_file(&name, regular.unix_permissions(0o755))
            .unwrap();
        zip.write_all(server).unwrap();
        files.insert(name, hex::encode(Sha256::digest(server)));
    }
    if let Some(name) = invalid.filter(|name| name.starts_with("../")) {
        zip.start_file(name, regular).unwrap();
        zip.write_all(b"outside").unwrap();
        files.insert(name.into(), hex::encode(Sha256::digest(b"outside")));
    }
    zip.start_file("release.json", regular).unwrap();
    let target = if invalid == Some("wrong-platform") {
        "wrong-platform".into()
    } else {
        native_target()
    };
    let mut manifest = json!({
        "format_version": format_version, "target": target, "version": build.version, "revision": build.commit_id,
        "source_dirty": false, "rustc": "rustc test", "files": files
    });
    if let Some(expires_at) = expires_at {
        manifest["expires_at"] = json!(expires_at);
    }
    serde_json::to_writer(&mut zip, &manifest).unwrap();
    if let Some(build_time) = build_time {
        zip.set_comment(format!("CodeAgent-Build-Time: {build_time}"))
            .unwrap();
    }
    let bytes = zip.finish().unwrap().into_inner();
    let mut message = b"codeagent.release-zip.v1\0".to_vec();
    message.extend(Sha256::digest(&bytes));
    (bytes, signing_key().sign(&message).to_bytes())
}
