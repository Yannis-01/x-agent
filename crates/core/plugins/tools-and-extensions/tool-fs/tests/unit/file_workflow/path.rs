//! Windows deny matching is ordinal and never widens an allow root.
use super::*;

#[cfg(windows)]
#[test]
fn unicode_deny_root_matches_its_native_case_alias() {
    let root = Path::new(r"D:\work\secret");
    let alias = Path::new(r"D:\WORK\SECRET");
    assert!(denied_by(Path::new(r"D:\work\secret\child.txt"), root));
    assert!(denied_by(Path::new(r"D:\WORK\SECRET\child.txt"), root));
    assert!(!denied_by(Path::new(r"D:\work\other.txt"), root));
    let _ = alias;
}

#[cfg(windows)]
#[test]
fn deny_matching_does_not_extend_beyond_the_root_components() {
    let root = Path::new(r"D:\work\secret");
    assert!(!denied_by(
        Path::new(r"D:\work\secret-sibling\child.txt"),
        root
    ));
    assert!(!denied_by(Path::new(r"D:\work\sec"), root));
}

#[cfg(not(windows))]
#[test]
fn non_windows_targets_use_plain_component_containment() {
    let root = Path::new("/work/secret");
    assert!(denied_by(Path::new("/work/secret/child"), root));
    assert!(!denied_by(Path::new("/work/other"), root));
}
