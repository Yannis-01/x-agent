use super::*;
use crate::file_system::path;
use fs_contracts::FsErrorCode;

#[cfg(any(
    target_vendor = "apple",
    target_os = "linux",
    target_os = "android",
    target_os = "redox"
))]
#[test]
fn conditional_delete_still_checks_the_captured_file_when_no_inode_is_available() {
    let dir = tempfile::tempdir().unwrap();
    let public = dir.path().join("note");
    let save = dir.path().join("pending-save");
    std::fs::write(&save, "new").unwrap();
    let target = path::resolve(&public, dir.path()).unwrap();
    let parent = ParentDir::open_existing(&target).unwrap();
    for (resource_error, replace) in [(Errno::NOSPC, false), (Errno::DQUOT, true)] {
        std::fs::write(&public, "old").unwrap();
        let before = fs::statat(&parent.dir, c"note", AtFlags::SYMLINK_NOFOLLOW).unwrap();
        let result = parent.remove_with_stage(
            &target,
            c"note",
            &before,
            Err(resource_error.into()),
            || {
                if replace {
                    std::fs::rename(&save, &public).unwrap();
                }
                Ok(())
            },
        );
        if replace {
            assert_eq!(result.unwrap_err().code, FsErrorCode::StaleVersion);
            assert_eq!(std::fs::read_to_string(&public).unwrap(), "new");
        } else {
            result.unwrap();
            assert!(!public.exists());
        }
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }
}

#[test]
fn conflicting_rollback_keeps_the_latest_save_and_reports_the_retained_entry() {
    let dir = tempfile::tempdir().unwrap();
    let public = dir.path().join("note");
    std::fs::write(&public, "first").unwrap();
    let target = path::resolve(&public, dir.path()).unwrap();
    let parent = ParentDir::open_existing(&target).unwrap();
    let before = fs::statat(&parent.dir, c"note", AtFlags::SYMLINK_NOFOLLOW).unwrap();
    let stage = StagingDirectory::create(&parent, OsStr::new("private")).unwrap();
    let recovery = target
        .key()
        .as_path()
        .with_file_name("private")
        .join("file");
    std::fs::write(&recovery, "intervening save").unwrap();
    std::fs::write(&public, "latest save").unwrap();

    let error = stage
        .removal_entry(&target)
        .finish(&parent, c"note", &before, &target)
        .unwrap_err();
    drop(stage);

    assert_eq!(error.code, FsErrorCode::StaleVersion);
    assert!(error.message.contains(recovery.to_str().unwrap()));
    assert_eq!(std::fs::read_to_string(public).unwrap(), "latest save");
    assert_eq!(
        std::fs::read_to_string(recovery).unwrap(),
        "intervening save"
    );
}

#[cfg(any(
    target_vendor = "apple",
    target_os = "linux",
    target_os = "android",
    target_os = "redox"
))]
#[test]
fn inode_exhaustion_in_a_shared_directory_can_use_a_private_ancestor() {
    use std::os::unix::fs::PermissionsExt;
    let root = tempfile::tempdir().unwrap();
    std::fs::set_permissions(root.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let shared = root.path().join("shared");
    std::fs::create_dir(&shared).unwrap();
    std::fs::set_permissions(&shared, std::fs::Permissions::from_mode(0o777)).unwrap();
    let public = shared.join("note");
    std::fs::write(&public, "old").unwrap();
    let target = path::resolve(&public, root.path()).unwrap();
    let parent = ParentDir::open_existing(&target).unwrap();
    let before = fs::statat(&parent.dir, c"note", AtFlags::SYMLINK_NOFOLLOW).unwrap();

    parent
        .remove_with_stage(&target, c"note", &before, Err(Errno::NOSPC.into()), || {
            Ok(())
        })
        .unwrap();

    assert_eq!(std::fs::read_dir(&shared).unwrap().count(), 0);
    assert_eq!(std::fs::read_dir(root.path()).unwrap().count(), 1);
}
