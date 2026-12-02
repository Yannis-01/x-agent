use super::{
    ActivationOutcome, Build, Phase, ReleaseInstall, build, put_existing_version, put_legacy_core,
    stage,
};
use std::{fs, os::unix::fs::symlink, path::Path};

const HEALTHY: &[u8] = b"#!/bin/sh\nexit 0\n";

fn directory(versions: &Path, build: &Build) -> std::path::PathBuf {
    versions.join(&build.version).join(&build.commit_id)
}

#[test]
fn failed_downgrade_to_previous_build_preserves_both_restored_pointer_targets() {
    let work = tempfile::tempdir().unwrap();
    let root = work.path();
    let install = ReleaseInstall::open(root).unwrap();
    let previous = build("3.0.0", 'a');
    let current = build("3.0.1", 'b');
    let previous_server = br#"#!/bin/sh
[ ! -f "${0%/*}/reject-health" ]
"#;
    stage(&install, &previous, previous_server);
    assert_eq!(
        install.activate_pending().unwrap(),
        ActivationOutcome::Committed,
        "{}",
        install.diagnose().unwrap()
    );
    stage(&install, &current, HEALTHY);
    assert_eq!(
        install.activate_pending().unwrap(),
        ActivationOutcome::Committed
    );
    let previous_pointer = fs::read(root.join("previous.json")).unwrap();
    let current_pointer = fs::read(root.join("current.json")).unwrap();
    let versions = root.join("versions");
    let previous_dir = directory(&versions, &previous);

    stage(&install, &previous, previous_server);
    fs::write(previous_dir.join("bin/reject-health"), b"fixture failure").unwrap();
    assert_eq!(
        install.activate_pending().unwrap(),
        ActivationOutcome::RolledBack
    );
    assert_eq!(install.status().unwrap().state, Phase::RolledBack);
    assert_eq!(
        fs::read(root.join("current.json")).unwrap(),
        current_pointer
    );
    assert_eq!(
        fs::read(root.join("previous.json")).unwrap(),
        previous_pointer
    );
    assert!(
        directory(&versions, &current)
            .join("bin/codeagent-server")
            .is_file()
    );
    assert!(previous_dir.join("bin/codeagent-server").is_file());
    assert_eq!(install.launch(&["--health-check"], || false).unwrap(), 0);
}

#[test]
fn committed_release_retires_all_obsolete_builds_and_retries_with_consistent_pointers() {
    let work = tempfile::tempdir().unwrap();
    let root = work.path().join("install");
    let install = ReleaseInstall::open(&root).unwrap();
    let versions = root.join("versions");
    let previous = build("1.2605.04.01", 'a');
    let candidate = build("1.2605.04.01", 'b');
    let version_dir = versions.join(&candidate.version);
    stage(&install, &previous, HEALTHY);
    assert_eq!(
        install.activate_pending().unwrap(),
        ActivationOutcome::Committed
    );
    put_legacy_core(&versions.join("1.0.0/abc1234"), HEALTHY);
    put_legacy_core(&version_dir.join("def5678"), HEALTHY);
    let outdated = directory(&versions, &build("3.0.0", 'b'));
    put_existing_version(&outdated, HEALTHY);
    let unowned = version_dir.join("manual-backup");
    fs::create_dir(&unowned).unwrap();
    fs::write(unowned.join("owned-by-user"), b"retain").unwrap();
    let outside = work.path().join("external-version");
    put_existing_version(&outside, HEALTHY);
    symlink(&outside, version_dir.join("9999999")).unwrap();
    let incomplete = version_dir.join("bad4444");
    fs::create_dir(&incomplete).unwrap();
    fs::write(incomplete.join("incomplete"), b"retain").unwrap();
    let staged = version_dir.join(".release-interrupted");
    fs::create_dir_all(staged.join("payload")).unwrap();
    fs::write(staged.join("staged-by-codeagent"), b"v1").unwrap();
    fs::write(staged.join("payload/partial"), b"interrupted extraction").unwrap();
    let unrelated = version_dir.join(".release-manual");
    fs::create_dir(&unrelated).unwrap();
    fs::write(unrelated.join("owned-by-user"), b"retain").unwrap();
    let retired = versions.join(".codeagent-retired-interrupted");
    fs::create_dir_all(retired.join("builds/0")).unwrap();
    fs::write(retired.join("retired-by-codeagent"), b"v1").unwrap();
    fs::write(retired.join("builds/0/partial"), b"interrupted deletion").unwrap();

    stage(&install, &candidate, HEALTHY);
    assert_eq!(
        install.activate_pending().unwrap(),
        ActivationOutcome::Committed
    );
    assert_eq!(install.current().unwrap(), Some(candidate.clone()));
    assert_eq!(install.previous().unwrap(), Some(previous.clone()));
    assert!(
        directory(&versions, &previous)
            .join("install.complete")
            .is_file()
    );
    assert!(
        directory(&versions, &candidate)
            .join("install.complete")
            .is_file()
    );
    assert!(!versions.join("1.0.0/abc1234").exists());
    assert!(!version_dir.join("def5678").exists());
    assert!(!outdated.exists());
    assert!(!staged.exists());
    assert_eq!(
        fs::read(unrelated.join("owned-by-user")).unwrap(),
        b"retain"
    );
    assert_eq!(fs::read(unowned.join("owned-by-user")).unwrap(), b"retain");
    assert_eq!(fs::read(incomplete.join("incomplete")).unwrap(), b"retain");
    assert_eq!(fs::read_link(version_dir.join("9999999")).unwrap(), outside);
    assert!(outside.join("install.complete").is_file());

    // A launcher may have exited after committing and before retiring all obsolete builds.
    let orphan = versions.join("1.2.0/abc1234");
    put_legacy_core(&orphan, HEALTHY);
    let previous_pointer = root.join("previous.json");
    let previous_bytes = fs::read(&previous_pointer).unwrap();
    fs::remove_file(&previous_pointer).unwrap();
    assert_eq!(
        install.activate_pending().unwrap(),
        ActivationOutcome::Unchanged
    );
    assert!(orphan.join("install.complete").is_file());
    fs::write(&previous_pointer, previous_bytes).unwrap();
    assert_eq!(
        install.activate_pending().unwrap(),
        ActivationOutcome::Unchanged
    );
    assert!(!orphan.exists());
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while retired.exists() {
        assert!(std::time::Instant::now() < deadline);
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert!(
        directory(&versions, &previous)
            .join("install.complete")
            .is_file()
    );
}
