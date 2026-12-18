//! 待审批列表按目录过滤时的目录比较：同一目录的不同写法必须匹配。
use super::same_directory;
use std::path::Path;

/// 同一目录在 Windows 上的常见写法：分隔符、盘符大小写、尾部分隔符和 verbatim 前缀。
#[test]
fn same_directory_accepts_every_spelling_of_one_directory() {
    let base = tempfile::tempdir().unwrap();
    let plain = base.path().to_path_buf();
    let text = plain.to_string_lossy().replace('\\', "/");
    assert!(same_directory(&plain, Path::new(&text)), "{text}");
    assert!(same_directory(Path::new(&text), &plain), "{text}");
    let trailing = format!("{text}/");
    assert!(same_directory(&plain, Path::new(&trailing)), "{trailing}");
    let upper = text.to_uppercase();
    assert!(same_directory(&plain, Path::new(&upper)), "{upper}");
    let verbatim = format!(r"\\?\{}", text.replace('/', "\\"));
    assert!(same_directory(&plain, Path::new(&verbatim)), "{verbatim}");
    let child = base.path().join("child").join("..").join("child2");
    assert!(same_directory(&child, &base.path().join("child2")));
}

/// 不同目录不能因为规范化而合并。
#[test]
fn same_directory_rejects_other_directories() {
    let base = tempfile::tempdir().unwrap();
    let other = base.path().join("other");
    assert!(!same_directory(base.path(), &other));
    let sibling = base.path().with_file_name(format!(
        "{}-sibling",
        base.path().file_name().unwrap().to_string_lossy()
    ));
    assert!(!same_directory(base.path(), &sibling));
}
