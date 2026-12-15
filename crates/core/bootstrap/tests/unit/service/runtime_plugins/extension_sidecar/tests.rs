//! 扩展脚本发现的目录排序、白名单和重复编号。

use super::*;
use std::fs;
use tempfile::TempDir;

#[test]
fn ut_discovery_accepts_only_existing_configured_scripts() {
    let entries = paths_from_list("missing.ts;;demo.ts");
    assert!(entries.is_empty());
}

#[test]
fn ut_directory_discovery_sorts_supported_scripts() {
    let directory = TempDir::new().unwrap();
    fs::write(directory.path().join("b.ts"), "").unwrap();
    fs::write(directory.path().join("a.mjs"), "").unwrap();
    fs::write(directory.path().join("ignored.txt"), "").unwrap();
    let entries = scan_extensions(directory.path().to_path_buf()).unwrap();
    assert_eq!(entries.len(), 2);
    assert!(entries[0].ends_with("a.mjs"));
    assert!(entries[1].ends_with("b.ts"));
}

#[test]
fn ut_load_request_uses_file_stem_and_parent() {
    let directory = TempDir::new().unwrap();
    let entry = directory.path().join("demo.ts");
    fs::write(&entry, "").unwrap();
    let request = load_request(&entry, "test-workspace", "demo".to_owned());
    assert_eq!(request.plugin_id, "demo");
    assert_eq!(request.directory, directory.path().to_string_lossy());
    assert_eq!(request.worktree, directory.path().to_string_lossy());
}

#[test]
fn ut_plugin_ids_load_user_and_project_duplicates() {
    let user = TempDir::new().unwrap();
    let project = TempDir::new().unwrap();
    let user_entry = user.path().join("demo.ts");
    let project_entry = project.path().join("demo.ts");
    fs::write(&user_entry, "").unwrap();
    fs::write(&project_entry, "").unwrap();
    let ids = plugin_ids(&[user_entry, project_entry]);
    assert_eq!(ids.len(), 2);
    assert_eq!(ids[0].0, "demo");
    assert_eq!(ids[1].0, "demo-2");
}

#[test]
fn ut_discovery_collects_user_and_project_scripts() {
    let user = TempDir::new().unwrap();
    let project = TempDir::new().unwrap();
    fs::create_dir_all(user.path().join("extensions")).unwrap();
    fs::create_dir_all(project.path().join(".cac/extensions")).unwrap();
    fs::write(user.path().join("extensions/user.ts"), "").unwrap();
    fs::write(project.path().join(".cac/extensions/project.ts"), "").unwrap();
    let entries = scan_extension_directories(vec![
        user.path().join("extensions"),
        project.path().join(".cac/extensions"),
    ]);
    assert_eq!(entries.len(), 2);
    assert!(entries[0].ends_with("user.ts"));
    assert!(entries[1].ends_with("project.ts"));
}

#[test]
fn ut_idle_exit_accepts_only_the_configured_range() {
    // SAFETY: 只有本用例读写该环境变量。
    unsafe { std::env::set_var(IDLE_EXIT_ENV, "120") };
    assert_eq!(idle_exit(), Duration::from_secs(120));
    unsafe { std::env::set_var(IDLE_EXIT_ENV, "5") };
    assert_eq!(idle_exit(), Duration::from_secs(DEFAULT_IDLE_EXIT_SECS));
    unsafe { std::env::remove_var(IDLE_EXIT_ENV) };
    assert_eq!(idle_exit(), Duration::from_secs(DEFAULT_IDLE_EXIT_SECS));
}
