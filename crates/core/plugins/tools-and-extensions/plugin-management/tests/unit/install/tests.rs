//! 缓存目录里的文件操作。

use super::*;
use std::fs;

fn make_tree(root: &Path, files: &[&str]) -> PathBuf {
    for file in files {
        let path = root.join(file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, file).unwrap();
    }
    root.to_path_buf()
}

#[test]
fn copying_leaves_out_version_control_directories() {
    let directory = tempfile::TempDir::new().unwrap();
    let source = make_tree(
        &directory.path().join("source"),
        &[
            "a.md",
            "skills/review/SKILL.md",
            ".git/HEAD",
            "nested/.git/config",
        ],
    );
    let target = directory.path().join("target");

    copy_tree(&source, &target).unwrap();

    assert!(target.join("a.md").is_file());
    assert!(target.join("skills/review/SKILL.md").is_file());
    assert!(!target.join(".git").exists());
    assert!(!target.join("nested/.git").exists());
    assert!(
        copy_tree(
            &directory.path().join("missing"),
            &directory.path().join("t2")
        )
        .is_err()
    );
}

#[test]
fn staging_replaces_an_existing_directory_completely() {
    let directory = tempfile::TempDir::new().unwrap();
    let source = make_tree(&directory.path().join("source"), &["new.md"]);
    let destination = directory.path().join("cache").join("1.0.0");
    make_tree(&destination, &["old.md", "nested/old.md"]);

    stage_tree(&source, &destination).unwrap();

    assert!(destination.join("new.md").is_file());
    assert!(!destination.join("old.md").exists());
    assert!(!destination.join("nested").exists());
    // 上级目录里不留临时目录。
    let siblings = fs::read_dir(destination.parent().unwrap()).unwrap().count();
    assert_eq!(siblings, 1);
}

#[test]
fn removing_a_missing_directory_succeeds() {
    let directory = tempfile::TempDir::new().unwrap();

    remove_tree(&directory.path().join("missing")).unwrap();
    make_tree(&directory.path().join("gone"), &["a.md"]);
    remove_tree(&directory.path().join("gone")).unwrap();
    assert!(!directory.path().join("gone").exists());
}

#[test]
fn orphan_markers_expire_after_the_retention_period() {
    let directory = tempfile::TempDir::new().unwrap();
    let version = make_tree(&directory.path().join("1.0.0"), &["a.md"]);

    assert!(!is_expired_orphan(&version, SystemTime::now()));
    mark_orphan(&version).unwrap();
    let marker: u64 = fs::read_to_string(version.join(ORPHAN_MARKER))
        .unwrap()
        .parse()
        .unwrap();
    let now = SystemTime::UNIX_EPOCH + Duration::from_secs(marker);
    assert!(!is_expired_orphan(&version, now));
    assert!(is_expired_orphan(&version, now + ORPHAN_RETENTION));
    // 已经有标记时不改动它的时间。
    mark_orphan(&version).unwrap();
    assert_eq!(
        fs::read_to_string(version.join(ORPHAN_MARKER)).unwrap(),
        marker.to_string()
    );
    clear_orphan_marker(&version).unwrap();
    clear_orphan_marker(&version).unwrap();
    assert!(!version.join(ORPHAN_MARKER).exists());
    fs::write(version.join(ORPHAN_MARKER), "not a timestamp").unwrap();
    assert!(is_expired_orphan(&version, SystemTime::now()));
}

#[test]
fn sweeping_marks_unused_versions_and_deletes_expired_ones() {
    let directory = tempfile::TempDir::new().unwrap();
    let cache = directory.path().join("cache");
    let used = make_tree(&cache.join("team").join("used").join("1.0.0"), &["a.md"]);
    let fresh = make_tree(&cache.join("team").join("fresh").join("1.0.0"), &["a.md"]);
    let expired = make_tree(&cache.join("team").join("expired").join("1.0.0"), &["a.md"]);
    // 时间戳为 0 的标记早已超过保留期。
    fs::write(expired.join(ORPHAN_MARKER), "0").unwrap();
    let stray = cache.join("team").join("stray.txt");
    fs::write(&stray, "not a directory").unwrap();

    let removed = sweep_orphans(&cache, |path| path == used);

    assert_eq!(removed.len(), 1);
    assert_eq!(removed[0], expired);
    assert!(!expired.exists());
    assert!(fresh.join(ORPHAN_MARKER).is_file());
    assert!(!used.join(ORPHAN_MARKER).exists());
    assert!(stray.is_file());
    assert!(sweep_orphans(&directory.path().join("missing"), |_| false).is_empty());
}
