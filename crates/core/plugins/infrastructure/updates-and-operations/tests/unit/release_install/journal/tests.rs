use super::*;
use crate::release_install::ReleaseSelection;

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
