use super::*;
use std::sync::Barrier;

#[test]
fn version_changes_with_the_filesystem_change_time() {
    let info = BY_HANDLE_FILE_INFORMATION::default();
    let mut basic = FILE_BASIC_INFO {
        LastWriteTime: 1_000,
        ChangeTime: 1_001,
        ..Default::default()
    };
    let previous = file_version(&info, &basic, 4);

    basic.ChangeTime = 1_002;

    assert_ne!(file_version(&info, &basic, 4), previous);
}

#[test]
fn different_targets_can_open_the_same_new_parent() {
    let temp = tempfile::tempdir().unwrap();
    let nested = temp.path().join("new").join("parent");
    let a = super::super::resolve(&nested.join("a.txt"), Path::new("")).unwrap();
    let b = super::super::resolve(&nested.join("b.txt"), Path::new("")).unwrap();
    let start = Barrier::new(2);

    std::thread::scope(|scope| {
        let first = scope.spawn(|| {
            start.wait();
            ParentDir::open(&a).unwrap();
        });
        start.wait();
        ParentDir::open(&b).unwrap();
        first.join().unwrap();
    });

    assert!(nested.is_dir());
}
