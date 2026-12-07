use super::*;
use crate::file_system::path;
use fs_contracts::FsErrorCode;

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

    let error = stage.finish_removal(c"note", &before, &target).unwrap_err();
    drop(stage);

    assert_eq!(error.code, FsErrorCode::StaleVersion);
    assert!(error.message.contains(recovery.to_str().unwrap()));
    assert_eq!(std::fs::read_to_string(public).unwrap(), "latest save");
    assert_eq!(
        std::fs::read_to_string(recovery).unwrap(),
        "intervening save"
    );
}
