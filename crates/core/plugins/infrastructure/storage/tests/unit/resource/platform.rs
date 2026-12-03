use super::BoundTarget;
use crate::resource::Medium;
use storage_contracts::storage::StorageError;

/// Darwin 资源键应与测试卷实际的大小写及 Unicode 规范化规则一致。
#[cfg(target_os = "macos")]
#[test]
fn ut_darwin_volume_name_aliases() {
    let root = tempfile::tempdir().unwrap();
    let original = root.path().join("Évents.jsonl");
    let decomposed = root.path().join("E\u{301}vents.jsonl");
    let lower = root.path().join("évents.jsonl");
    std::fs::write(&original, b"1\n").unwrap();
    let key = BoundTarget::open(original)
        .unwrap()
        .key(Medium::Jsonl)
        .unwrap();
    assert!(
        decomposed.exists(),
        "test requires a Darwin normalization-insensitive local volume"
    );
    assert_eq!(
        key,
        BoundTarget::open(decomposed)
            .unwrap()
            .key(Medium::Jsonl)
            .unwrap()
    );
    let lower_key = BoundTarget::open(lower.clone())
        .unwrap()
        .key(Medium::Jsonl)
        .unwrap();
    assert_eq!(key == lower_key, lower.exists());
}

#[test]
fn ut_parent_cannot_redirect_a_bound_target() {
    let workspace = tempfile::tempdir().unwrap();
    let parent = workspace.path().join("project");
    let original = workspace.path().join("original");
    std::fs::create_dir(&parent).unwrap();
    std::fs::write(parent.join("bytes"), b"original").unwrap();
    let bound = BoundTarget::open(parent.join("bytes")).unwrap();
    assert!(bound.key(Medium::File).is_ok());
    match std::fs::rename(&parent, &original) {
        Ok(()) => {
            std::fs::create_dir(&parent).unwrap();
            std::fs::write(parent.join("bytes"), b"bystander").unwrap();
            assert!(matches!(bound.remove(), Err(StorageError::Conflict(_))));
            assert_eq!(std::fs::read(parent.join("bytes")).unwrap(), b"bystander");
            assert_eq!(std::fs::read(original.join("bytes")).unwrap(), b"original");
        }
        #[cfg(windows)]
        Err(error) => {
            assert_eq!(error.kind(), std::io::ErrorKind::PermissionDenied);
            assert_eq!(std::fs::read(parent.join("bytes")).unwrap(), b"original");
        }
        #[cfg(not(windows))]
        Err(error) => panic!("rename of bound directory failed: {error}"),
    }
}

/// 接近文件名上限的目标仍能取得租约，且同一目标只有一个租约名。
#[test]
fn ut_long_target_names_keep_a_bounded_writer_lease() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join(format!("{}.jsonl", "a".repeat(240)));
    let first = BoundTarget::open(path.clone()).unwrap();
    let lease = first.try_writer_lock().unwrap();
    assert!(lease.is_some());
    let second = BoundTarget::open(path).unwrap();
    assert!(second.try_writer_lock().unwrap().is_none());
    drop(lease);
    assert!(second.try_writer_lock().unwrap().is_some());
}

/// NTFS 短文件名与长文件名指向同一文件时，应归并为同一目标与租约名。
#[cfg(windows)]
#[test]
fn ut_windows_short_name_aliases_share_one_target() {
    let root = tempfile::tempdir().unwrap();
    let long = root.path().join("longname-events-0001.jsonl");
    std::fs::write(&long, b"").unwrap();
    let long_target = BoundTarget::open(long.clone()).unwrap();
    // 大小写别名同样经由规范名称归并，在任何 Windows 卷上都可以验证。
    let upper = root.path().join("LONGNAME-EVENTS-0001.JSONL");
    assert_eq!(BoundTarget::open(upper).unwrap().name, long_target.name);
    let short = root.path().join("LONGNA~1.JSON");
    if !short.exists() {
        eprintln!("test volume does not create 8.3 short names");
        return;
    }
    let long_target = BoundTarget::open(long.clone()).unwrap();
    let short_target = BoundTarget::open(short).unwrap();
    assert_eq!(short_target.name, long_target.name);
    assert_eq!(
        short_target.key(Medium::Jsonl).unwrap(),
        long_target.key(Medium::Jsonl).unwrap()
    );
}
