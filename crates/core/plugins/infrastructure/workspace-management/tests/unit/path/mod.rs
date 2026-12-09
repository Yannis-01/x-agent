use crate::path::canonical_root;
use crate::workspace::WorkspaceError;

#[test]
fn resolves_relative_segments_to_the_same_directory() {
    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir(root.path().join("nested")).unwrap();
    let nested = root.path().join("nested");
    let indirect = nested.join("..").join("nested");
    assert_eq!(
        canonical_root(&nested).unwrap(),
        canonical_root(&indirect).unwrap()
    );
}

#[test]
fn keeps_parent_and_child_directories_distinct() {
    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir(root.path().join("child")).unwrap();
    let parent = canonical_root(root.path()).unwrap();
    let child = canonical_root(&root.path().join("child")).unwrap();
    assert_ne!(parent, child);
    assert_eq!(child, parent.join("child"));
}

#[test]
fn rejects_files_and_missing_directories() {
    let root = tempfile::tempdir().unwrap();
    let file = root.path().join("file.txt");
    std::fs::write(&file, "content").unwrap();
    assert_eq!(canonical_root(&file), Err(WorkspaceError::NotDirectory));
    assert_eq!(
        canonical_root(&root.path().join("missing")),
        Err(WorkspaceError::NotDirectory)
    );
}

#[test]
fn result_has_no_verbatim_prefix() {
    let root = tempfile::tempdir().unwrap();
    let resolved = canonical_root(root.path()).unwrap();
    let text = resolved.to_string_lossy();
    assert!(!text.starts_with(r"\\?\"), "{text}");
    assert!(resolved.is_absolute());
}

#[cfg(windows)]
#[test]
fn windows_paths_compare_with_filesystem_casing() {
    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir(root.path().join("MixedCase")).unwrap();
    let upper = canonical_root(&root.path().join("MixedCase")).unwrap();
    let lower = canonical_root(&root.path().join("mixedcase")).unwrap();
    assert_eq!(upper, lower);
}

#[cfg(unix)]
#[test]
fn symlinks_resolve_to_their_target() {
    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir(root.path().join("target")).unwrap();
    std::os::unix::fs::symlink(root.path().join("target"), root.path().join("link")).unwrap();
    assert_eq!(
        canonical_root(&root.path().join("link")).unwrap(),
        canonical_root(&root.path().join("target")).unwrap()
    );
    let _: PathBuf = root.path().to_path_buf();
}
