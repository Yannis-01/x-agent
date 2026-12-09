//! 插件管理使用的路径。

use super::*;

#[test]
fn every_record_sits_under_the_plugin_root() {
    let config = PluginConfig::new("/plugins", "/work/project");

    assert_eq!(
        config.installed_file(),
        PathBuf::from("/plugins").join(INSTALLED_FILE)
    );
    assert_eq!(
        config.marketplaces_file(),
        PathBuf::from("/plugins").join(MARKETPLACES_FILE)
    );
    assert_eq!(
        config.marketplace_dir("team"),
        PathBuf::from("/plugins")
            .join(MARKETPLACES_DIR)
            .join("team")
    );
    assert_eq!(
        config.version_dir("team", "toolkit", "1.0.0"),
        PathBuf::from("/plugins")
            .join(CACHE_DIR)
            .join("team")
            .join("toolkit")
            .join("1.0.0")
    );
    assert_eq!(
        config.data_dir("team", "toolkit"),
        PathBuf::from("/plugins")
            .join(DATA_DIR)
            .join("team")
            .join("toolkit")
    );
}

#[test]
fn paths_that_differ_only_in_spelling_name_the_same_place() {
    let directory = tempfile::TempDir::new().unwrap();
    let project = directory.path().join("project");
    std::fs::create_dir(&project).unwrap();

    assert!(same_path(&project, &project.join(".")));
    assert!(same_path(
        &project,
        &directory.path().join("other").join("..").join("project")
    ));
    assert!(!same_path(&project, &directory.path().join("other")));
    assert!(same_path(Path::new("/a/b"), Path::new("/a/./b")));
}

#[test]
fn timestamps_are_rfc3339_to_the_second() {
    let now = now();

    assert_eq!(now.len(), "2026-01-02T03:04:05Z".len(), "{now}");
    assert!(now.ends_with('Z'), "{now}");
    assert!(chrono::DateTime::parse_from_rfc3339(&now).is_ok(), "{now}");
}
