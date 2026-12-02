//! The verified parent directory refuses links and publishes only inside itself.

use super::*;
use std::{io::Write, os::unix::fs::symlink};

#[test]
fn a_linked_component_is_refused_and_nothing_is_created_behind_it() {
    let temp = tempfile::tempdir().unwrap();
    let real = temp.path().join("real");
    let outside = temp.path().join("outside");
    fs::create_dir(&real).unwrap();
    fs::create_dir(&outside).unwrap();
    let target = resolve(&real.join("note.txt"), Path::new("")).unwrap();
    fs::rename(&real, temp.path().join("moved")).unwrap();
    symlink(&outside, &real).unwrap();

    let error = ParentDir::open(&target).err().unwrap();

    assert_eq!(error.code, FsErrorCode::StaleVersion);
    assert_eq!(fs::read_dir(&outside).unwrap().count(), 0);
}

#[test]
fn a_link_at_the_destination_name_is_not_followed() {
    let temp = tempfile::tempdir().unwrap();
    let outside = temp.path().join("outside.txt");
    fs::write(&outside, "outside").unwrap();
    let target = resolve(&temp.path().join("note.txt"), Path::new("")).unwrap();
    let parent = ParentDir::open(&target).unwrap();
    symlink(&outside, temp.path().join("note.txt")).unwrap();

    let error = parent.stat(&target).unwrap_err();

    assert_eq!(error.code, FsErrorCode::NotRegularFile);
    assert_eq!(fs::read_to_string(&outside).unwrap(), "outside");
}

#[test]
fn publication_is_relative_to_the_verified_directory_and_matches_path_stats() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path().join("nested");
    let target = resolve(&dir.join("note.txt"), Path::new("")).unwrap();
    let parent = ParentDir::open(&target).unwrap();
    assert!(parent.stat(&target).unwrap().is_none());

    let staged = OsStr::new(".codeagent-fs-staged");
    parent
        .create(staged)
        .unwrap()
        .write_all(b"content")
        .unwrap();
    parent.publish(staged, true).unwrap();

    assert_eq!(fs::read_to_string(dir.join("note.txt")).unwrap(), "content");
    let info = parent.stat(&target).unwrap().unwrap();
    assert_eq!(info.kind, FsEntryType::File);
    assert_eq!(info.size, 7);
    assert_eq!(
        Some(info.version),
        stat(&target).unwrap().map(|info| info.version)
    );
}
