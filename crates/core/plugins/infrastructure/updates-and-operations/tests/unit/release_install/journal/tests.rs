use super::*;
use crate::release_install::{ReleaseInstall, ReleaseSelection};

#[test]
fn staged_archive_requires_the_persisted_digest_to_match() {
    let candidate = Build::new("4.0.0", &"a".repeat(40)).unwrap();
    let target = ReleaseSelection::new("4.0.0".into(), Some(candidate.commit_id.clone())).unwrap();
    let mut status = Status {
        state: Phase::Staged,
        candidate: Some(candidate),
        candidate_sha256: Some("aa".repeat(32)),
        ..Status::default()
    };

    assert!(status.staged_matches(&target, Some(&"AA".repeat(32))));
    assert!(!status.staged_matches(&target, Some(&"bb".repeat(32))));
    assert!(status.staged_matches(&target, None));

    status.candidate_sha256 = None;
    assert!(!status.staged_matches(&target, Some(&"aa".repeat(32))));
}

#[test]
fn staged_installer_uses_its_own_digest_for_a_forced_match() {
    let target = ReleaseSelection::new("4.0.0".into(), None).unwrap();
    let status = Status {
        state: Phase::Staged,
        candidate_sha256: None,
        installer: Some(crate::release_install::installer::InstallerCandidate {
            target: target.clone(),
            sha256: "aa".repeat(32),
            kind: Default::default(),
            signature: Some("00".repeat(64)),
            build_time: None,
        }),
        ..Status::default()
    };

    assert!(status.staged_matches(&target, Some(&"AA".repeat(32))));
    assert!(!status.staged_matches(&target, Some(&"bb".repeat(32))));
}

#[test]
fn flat_journal_preserves_archive_digest_and_manifest_evidence() {
    let root = tempfile::tempdir().unwrap();
    let install = ReleaseInstall::open(root.path()).unwrap();
    install.initialize_journal().unwrap();
    let status = Status {
        state: Phase::Staged,
        candidate: Some(Build::new("4.0.0", &"c".repeat(40)).unwrap()),
        candidate_sha256: Some("aa".repeat(32)),
        manifest_required: true,
        ..Status::default()
    };
    install.write_journal(&status).unwrap();

    let restored = install.status().unwrap();
    assert_eq!(
        restored.candidate_sha256.as_deref(),
        Some("aa".repeat(32).as_str())
    );
    assert!(restored.manifest_required);
}
