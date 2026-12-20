//! 会话列表过滤的路径口径：规范化、同目录判定与目录前缀。

use super::*;

#[test]
fn same_directory_compares_canonical_forms_and_falls_back_to_the_raw_path() {
    let dir = tempfile::tempdir().unwrap();
    let canonical = dir.path().canonicalize().unwrap();
    assert!(same_directory(dir.path(), &canonical));
    // 只有一方能规范化（另一方不存在）时视为不同。
    assert!(!same_directory(dir.path(), Path::new("/nowhere")));
    // 双方都无法规范化：比较原路径。
    assert!(same_directory(Path::new("/p"), Path::new("/p")));
    assert!(!same_directory(Path::new("/p"), Path::new("/q")));
    assert_eq!(canonical_or_self(Path::new("/p")), PathBuf::from("/p"));
}

#[test]
fn is_under_accepts_the_root_itself_and_every_descendant() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().to_path_buf();
    let nested = root.join("src").join("session");
    std::fs::create_dir_all(&nested).unwrap();
    assert!(is_under(&root, &root), "the root itself is under the root");
    assert!(is_under(&nested, &root), "a descendant is under the root");
    assert!(
        !is_under(&root, &nested),
        "a parent is not under its own child"
    );
    // 只有前缀相同的兄弟目录不算：`/proj` 与 `/proj-other` 是两棵不同的树。
    let sibling = format!("{}-other", root.display());
    assert!(!is_under(Path::new(&sibling), &root));
}

#[test]
fn is_under_compares_case_insensitively_only_on_windows() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().to_path_buf();
    let upper = PathBuf::from(root.to_string_lossy().to_uppercase());
    #[cfg(windows)]
    assert!(is_under(&upper, &root));
    #[cfg(not(windows))]
    assert!(!is_under(&upper, &root));
}
