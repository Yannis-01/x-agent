use super::*;

/// UT: Never mark an unfinished or undelivered task as fully settled.
#[test]
fn ut_record_binds_delivery_to_safe_completion() {
    let root = tempfile::tempdir().unwrap();
    let run = Run::create(root.path()).unwrap();
    assert!(read(run.path()).unwrap().accepted.is_none());
    run.accept(HeadlessAccepted {
        session_id: "s".into(),
        submission_id: "q".into(),
    })
    .unwrap();
    run.delivered().unwrap();
    assert!(!read(run.path()).unwrap().reclaim_candidate);
    assert!(read(run.path()).unwrap().delivered_at.is_none());
    run.settled("r".into());
    assert!(!read(run.path()).unwrap().reclaim_candidate);
    assert!(read(run.path()).unwrap().delivered_at.is_none());
    run.delivered().unwrap();
    let record = read(run.path()).unwrap();
    assert_eq!(record.run_id.as_deref(), Some("r"));
    assert!(record.delivered_at.is_some());
    assert!(record.reclaim_candidate);
    assert!(run.path().is_dir());
    assert_eq!(record.accepted.unwrap().submission_id, "q");
}

/// UT: A copied marker cannot claim another private directory.
#[test]
fn ut_private_run_rejects_copied_ownership() {
    let root = tempfile::tempdir().unwrap();
    let a = Run::create(root.path()).unwrap();
    let b = Run::create(root.path()).unwrap();
    fs::copy(a.path().join(MARKER), b.path().join(MARKER)).unwrap();
    assert!(read(b.path()).is_err());
}
