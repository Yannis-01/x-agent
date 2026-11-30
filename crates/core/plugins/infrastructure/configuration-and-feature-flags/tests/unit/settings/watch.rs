use super::*;
use std::{fs, thread};
use tempfile::tempdir;

#[test]
fn native_notifications_only_schedule_active_files_after_the_stability_window() {
    let temp = tempdir().unwrap();
    let dir = fs::canonicalize(temp.path()).unwrap();
    let active = dir.join("settings.json");
    let unrelated = dir.join("untouched.json");
    fs::write(&active, "{}").unwrap();
    let mut watch = DirectoryWatch {
        leases: 1,
        ..Default::default()
    };
    watch.configure(BTreeSet::from([active.clone()]));
    assert!(
        watch
            .native
            .as_ref()
            .is_some_and(|n| n.directories.contains(&dir))
    );
    watch.batch(false, Instant::now()); // initial missed-event reconciliation
    fs::write(&unrelated, "{}").unwrap();
    fs::write(&active, r#"{"external":true}"#).unwrap();
    let stop = Instant::now() + Duration::from_secs(5);
    loop {
        let batch = watch.batch(false, Instant::now());
        assert!(!batch.files.contains_key(&unrelated));
        assert!(
            !batch.files.contains_key(&active),
            "file read before stable"
        );
        if watch.pending.contains_key(&active) {
            break;
        }
        assert!(Instant::now() < stop, "no native event");
        thread::sleep(Duration::from_millis(10));
    }
    let due = *watch.pending.get(&active).unwrap();
    assert_eq!(
        watch
            .batch(false, due + Duration::from_millis(100))
            .files
            .get(&active),
        Some(&true)
    );
    // Multiple platform notifications for a single write can arrive together, but an
    // identical on-disk document is filtered by the accepted layer hash at inspection.
    watch.configure(BTreeSet::new());
    assert!(watch.native.is_none());
    assert!(watch.pending.is_empty());
}

#[test]
fn missing_parent_replacement_updates_native_subscriptions() {
    let temp = tempdir().unwrap();
    let root = fs::canonicalize(temp.path()).unwrap();
    let parent = root.join(".cac");
    let file = parent.join("settings.json");
    let mut watch = DirectoryWatch {
        leases: 1,
        ..Default::default()
    };
    watch.configure(BTreeSet::from([file.clone()]));
    assert!(watch.native.as_ref().unwrap().directories.contains(&root));
    fs::create_dir(&parent).unwrap();
    watch.batch(false, Instant::now());
    assert!(watch.native.as_ref().unwrap().directories.contains(&parent));
    assert_eq!(
        watch.batch(true, Instant::now()).files.get(&file),
        Some(&true)
    );
}

#[test]
fn fallback_polling_global_interval_and_delete_grace() {
    let temp = tempdir().unwrap();
    let root = fs::canonicalize(temp.path()).unwrap();
    let file = root.join("absent");
    let mut watch = DirectoryWatch::default();
    watch.configure(BTreeSet::from([file.clone()]));
    let now = Instant::now();
    let first = watch.batch(false, now);
    assert_eq!(first.files.get(&file), Some(&false)); // fallback uses content review
    assert!(first.poll_global);
    assert!(
        !watch
            .batch(false, now + Duration::from_millis(400))
            .poll_global
    );
    watch.event(now, &file);
    let before = watch.batch(false, now + STABLE);
    assert!(before.files.is_empty());
    assert!(before.poll_global);
    assert_eq!(
        watch.batch(false, now + DELETE_GRACE).files.get(&file),
        Some(&true)
    );
}
