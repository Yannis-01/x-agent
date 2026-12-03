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
