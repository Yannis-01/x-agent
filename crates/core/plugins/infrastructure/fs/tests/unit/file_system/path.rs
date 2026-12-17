//! The verified parent directory refuses links and publishes only inside itself.

use super::*;
#[cfg(unix)]
use std::os::unix::fs::symlink;
use std::{ffi::OsStr, io::Write};

#[cfg(unix)]
#[test]
fn a_save_at_the_conditional_delete_boundary_preserves_the_new_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("note");
    fs::write(&path, "old").unwrap();
    let target = resolve(&path, dir.path()).unwrap();
    let parent = ParentDir::open_existing(&target).unwrap();
    let version = parent.stat(&target).unwrap().unwrap().version;
    let save = dir.path().join("editor-save");
    fs::write(&save, "new").unwrap();

    let result = parent.remove_if_version(&target, &version, || {
        fs::rename(save, &path).unwrap();
        Ok(())
    });

    assert_eq!(result.unwrap_err().code, FsErrorCode::StaleVersion);
    assert_eq!(fs::read_to_string(&path).unwrap(), "new");
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
}

#[cfg(unix)]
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

#[cfg(unix)]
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

    let staging_name = OsStr::new(".codeagent-fs-staged");
    let mut staged = parent.stage(staging_name).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let storage = fs::metadata(dir.join(staging_name)).unwrap();
        assert!(storage.is_dir());
        assert_eq!(storage.permissions().mode() & 0o077, 0);
    }
    staged.file().write_all(b"content").unwrap();
    staged.publish(false).unwrap();
    let published = stat_file(staged.file()).unwrap();
    drop(staged);

    assert_eq!(fs::read_to_string(dir.join("note.txt")).unwrap(), "content");
    assert!(!dir.join(staging_name).exists());
    let info = parent.stat(&target).unwrap().unwrap();
    assert_eq!(info.kind, FsEntryType::File);
    assert_eq!(info.size, 7);
    assert_eq!(
        Some(info.version),
        stat(&target).unwrap().map(|info| info.version)
    );
    #[cfg(unix)]
    assert_eq!(
        published.version,
        parent.stat(&target).unwrap().unwrap().version
    );
    #[cfg(windows)]
    assert_eq!(published.size, 7);
}

#[test]
fn dropping_an_unpublished_stage_removes_its_entry() {
    let temp = tempfile::tempdir().unwrap();
    let target = resolve(&temp.path().join("note.txt"), Path::new("")).unwrap();
    let parent = ParentDir::open(&target).unwrap();
    let name = OsStr::new(".codeagent-fs-staged");
    let staged = parent.stage(name).unwrap();
    staged.file().write_all(b"unpublished").unwrap();
    #[cfg(windows)]
    {
        let mut permissions = staged.file().metadata().unwrap().permissions();
        permissions.set_readonly(true);
        staged.file().set_permissions(permissions).unwrap();
    }

    drop(staged);

    assert!(!temp.path().join(name).exists());
    assert!(parent.stat(&target).unwrap().is_none());
}

#[test]
fn ut_independent_publishers_contend_only_on_the_same_file() {
    let dir = tempfile::tempdir().unwrap();
    let first = dir.path().join("a");
    let second = dir.path().join("b");
    fs::write(&first, "before").unwrap();
    fs::write(&second, "unrelated").unwrap();
    let a = resolve(&first, dir.path()).unwrap();
    let b = resolve(&second, dir.path()).unwrap();
    let writer = ParentDir::open_existing(&a)
        .unwrap()
        .lock_for_publish(&a)
        .unwrap();
    let competing = ParentDir::open_existing(&a).unwrap();
    assert_eq!(
        competing.lock_for_publish(&a).unwrap_err().code,
        FsErrorCode::StaleVersion
    );
    assert!(
        ParentDir::open_existing(&b)
            .unwrap()
            .lock_for_publish(&b)
            .is_ok()
    );
    drop(writer);
    assert!(competing.lock_for_publish(&a).is_ok());
}
