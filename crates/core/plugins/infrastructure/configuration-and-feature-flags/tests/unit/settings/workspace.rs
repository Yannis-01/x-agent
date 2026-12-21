use super::*;

/// UT for resolving configured paths and suppressing a duplicate additional root.
#[test]
fn ut_settings_paths_expand_normalize_and_deduplicate() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().join("home");
    let configured = PathBuf::from("~/cafe\u{301}");
    let expected = home.join("caf\u{e9}");
    std::fs::create_dir_all(&expected).unwrap();

    let paths = SettingsPaths::from_values(home.clone(), Some(configured), Some(expected.clone()));

    assert_eq!(paths.user_dir, expected);
    assert_eq!(paths.additional_dir, None);
    assert_eq!(paths.home_dir, home);
}
