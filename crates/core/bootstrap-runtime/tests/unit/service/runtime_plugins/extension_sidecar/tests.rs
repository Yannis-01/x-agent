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
fn ut_configured_extensions_reads_local_entries() {
    let root = TempDir::new().unwrap();
    let script = root.path().join("demo.ts");
    fs::write(&script, "").unwrap();
    let config = root.path().join("extensions.json");
    fs::write(
        &config,
        serde_json::json!({
            "extensions": [
                "./demo.ts",
                ["./demo.ts", { "answer": 42 }],
                { "path": "./demo.ts", "options": { "answer": 42 } },
                "npm-package",
                "missing.ts"
            ]
        })
        .to_string(),
    )
    .unwrap();

    let entries = configured_extensions(vec![(config, root.path().to_path_buf())]);

    assert_eq!(entries.len(), 3);
    assert!(entries.iter().all(|entry| entry == &script));
}

#[test]
fn ut_configured_entries_are_deduplicated_after_auto_scan() {
    let root = TempDir::new().unwrap();
    let script = root.path().join("demo.ts");
    fs::write(&script, "").unwrap();

    let entries = deduplicate_extension_paths(vec![
        script.clone(),
        root.path().join("./demo.ts"),
        script.clone(),
    ]);

    assert_eq!(entries, vec![script]);
}

#[test]
fn ut_extension_meta_records_first_updated_and_same_states() {
    let directory = TempDir::new().unwrap();
    let entry = directory.path().join("demo.ts");
    fs::write(&entry, "").unwrap();
    let meta_dir = directory.path().join("meta");
    let entries = vec![("demo".to_owned(), entry)];

    assert_eq!(touch_extension_meta(&entries, &meta_dir), vec!["first"]);
    assert_eq!(touch_extension_meta(&entries, &meta_dir), vec!["same"]);

    let path = meta_dir.join("extension-meta.json");
    let mut store = read_extension_meta(&path);
    store
        .get_mut("demo")
        .unwrap()
        .as_object_mut()
        .unwrap()
        .insert("fingerprint".to_owned(), serde_json::json!("stale"));
    fs::write(&path, serde_json::to_string_pretty(&store).unwrap()).unwrap();

    assert_eq!(touch_extension_meta(&entries, &meta_dir), vec!["updated"]);
}

#[test]
fn ut_npm_entries_and_entrypoints_are_resolved() {
    let root = TempDir::new().unwrap();
    let config = root.path().join("extensions.json");
    fs::write(
        &config,
        serde_json::json!({
            "extensions": [
                "demo-extension",
                ["demo-extension", { "version": "1.2.3", "registry": "https://example.invalid" }],
                "./demo.ts"
            ]
        })
        .to_string(),
    )
    .unwrap();

    let entries = npm_extensions(vec![(config, root.path().to_path_buf())]);
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0].spec, "demo-extension");
    assert_eq!(
        entries[1].options.get("version"),
        Some(&serde_json::json!("1.2.3"))
    );
    assert_eq!(entries[1].spec, "demo-extension");

    let package = root.path().join("node_modules/demo-extension");
    fs::create_dir_all(package.join("dist")).unwrap();
    fs::write(
        package.join("package.json"),
        serde_json::json!({"version": "1.2.3", "main": "./dist/entry.js"}).to_string(),
    )
    .unwrap();
    fs::write(package.join("dist/entry.js"), "export {}\n").unwrap();

    assert_eq!(package_version(&package).as_deref(), Some("1.2.3"));
    assert_eq!(
        npm_entrypoint(&package),
        Some(package.join("dist/entry.js"))
    );
    assert_eq!(bare_package_name("demo-extension"), "demo-extension");
    assert_eq!(bare_package_name("@scope/demo@1.2.3"), "@scope/demo");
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

#[test]
fn legacy_prefixed_id_is_skipped() {
    let directory = TempDir::new().unwrap();
    let colliding = directory.path().join("plugin-extension:x.ts");
    let ordinary = directory.path().join("demo.ts");
    fs::write(&colliding, "").unwrap();
    fs::write(&ordinary, "").unwrap();

    let ids = plugin_ids(&[colliding, ordinary]);

    assert_eq!(ids.len(), 1);
    assert_eq!(ids[0].0, "demo");
}

#[test]
fn disabled_flag_without_legacy_does_not_mount() {
    assert!(!sidecar_required(false, false, false, true));
    assert!(!sidecar_required(false, false, false, false));
}

#[test]
fn disabled_flag_keeps_legacy_extensions() {
    assert!(sidecar_required(false, true, false, false));
    assert!(sidecar_required(false, false, true, false));
}

#[test]
fn plugin_only_extensions_mount_sidecar() {
    assert!(sidecar_required(true, false, false, true));
    assert!(!sidecar_required(true, false, false, false));
}

#[test]
fn missing_tool_runtime_fails_mount() {
    assert!(missing_tool_runtime_is_fatal(true));
    assert!(!missing_tool_runtime_is_fatal(false));
}

#[test]
fn flag_off_without_tool_runtime_keeps_legacy_behavior() {
    // 开关关闭 + 缺少 ToolRuntimeService：旧扩展按原逻辑处理，不算错误。
    assert!(sidecar_required(false, true, false, false));
    assert!(!missing_tool_runtime_is_fatal(false));
}

#[test]
fn profile_without_legacy_targets_does_not_skip_plugin_extensions() {
    // session profile 存在但没有绑定任何旧扩展文件（空 entries 的 all() 为真）：
    // 插件扩展开启时仍要挂载，关闭时才提前返回。
    assert!(!profile_skips_mount(true, true));
    assert!(profile_skips_mount(true, false));
    assert!(!profile_skips_mount(false, false));
}

#[test]
fn feature_is_enabled_by_default() {
    unsafe { std::env::remove_var("CODEAGENT_PLUGIN_EXTENSIONS") };
    assert!(plugin_extensions_enabled());
    for value in ["0", "false", "off", "no", "FALSE"] {
        unsafe { std::env::set_var("CODEAGENT_PLUGIN_EXTENSIONS", value) };
        assert!(!plugin_extensions_enabled(), "{value}");
    }
    unsafe { std::env::set_var("CODEAGENT_PLUGIN_EXTENSIONS", "1") };
    assert!(plugin_extensions_enabled());
    unsafe { std::env::remove_var("CODEAGENT_PLUGIN_EXTENSIONS") };
}

#[test]
fn runtime_entry_availability_follows_the_override() {
    let directory = TempDir::new().unwrap();
    let entry = directory.path().join("main.ts");
    fs::write(&entry, "").unwrap();
    unsafe { std::env::set_var("CODEAGENT_SIDECAR_RUNTIME", &entry) };
    assert!(runtime_entry_available());
    unsafe {
        std::env::set_var(
            "CODEAGENT_SIDECAR_RUNTIME",
            entry.with_file_name("missing.ts"),
        )
    };
    assert!(!runtime_entry_available());
    unsafe { std::env::remove_var("CODEAGENT_SIDECAR_RUNTIME") };
}
