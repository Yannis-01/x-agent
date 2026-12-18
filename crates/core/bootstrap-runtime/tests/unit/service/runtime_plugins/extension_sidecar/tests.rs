//! 扩展脚本发现的目录排序、白名单和重复编号。

use super::*;
use crate::models::ServerState;
use crate::service::builtin_runtime::BuiltinRuntime;
use codeagent_plugin_sdk_integration::sse_event_bus::{
    EventBusOptions, PublicEventCatalog, SseEventBusConfig, SseEventBusPlugin, SseEventBusService,
};
use std::fs;
use std::sync::Arc;
use tempfile::TempDir;

/// 环境变量是进程级的，挂载用例串行执行。
static MOUNT_ENV: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// 建一个带 SSE 总线与工具运行时的宿主，并返回可挂载的运行时与状态。
async fn mountable_host() -> (BuiltinRuntime, ServerState) {
    let mut runtime = BuiltinRuntime::new();
    mount_sse_bus(&mut runtime).await;
    let handle = super::super::tool_runtime::mount(&mut runtime)
        .await
        .unwrap();
    let mut state = ServerState::default();
    state.tool_runtime = Some(Arc::new(handle));
    (runtime, state)
}

/// 挂一个最小的事件总线；扩展 sidecar 的 `inject` 需要它。
async fn mount_sse_bus(runtime: &mut BuiltinRuntime) {
    runtime
        .mount_service::<_, SseEventBusService>(
            SseEventBusPlugin,
            SseEventBusConfig {
                catalog: PublicEventCatalog::default(),
                options: EventBusOptions::default(),
                scopes: None,
                output: None,
            },
        )
        .await
        .unwrap();
}

fn set_mount_env(extensions: Option<&str>, legacy: Option<&str>) {
    match extensions {
        Some(value) => unsafe { std::env::set_var("CODEAGENT_PLUGIN_EXTENSIONS", value) },
        None => unsafe { std::env::remove_var("CODEAGENT_PLUGIN_EXTENSIONS") },
    }
    match legacy {
        Some(value) => unsafe { std::env::set_var("CODEAGENT_SIDECAR_EXTENSIONS", value) },
        None => unsafe { std::env::remove_var("CODEAGENT_SIDECAR_EXTENSIONS") },
    }
}

fn published_service(runtime: &BuiltinRuntime) -> bool {
    runtime
        .context()
        .get::<plugin_management_contracts::PluginExtensionService>()
        .is_ok()
}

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
    assert_eq!(ids[0].0, "demo@local");
    assert_eq!(ids[1].0, "demo@local-2");
}

#[test]
fn ut_plugin_ids_use_package_and_npm_names() {
    let local = TempDir::new().unwrap();
    fs::create_dir_all(local.path().join("pkg")).unwrap();
    fs::write(
        local.path().join("pkg/package.json"),
        r#"{"name":"@scope/demo"}"#,
    )
    .unwrap();
    fs::write(local.path().join("pkg/index.ts"), "").unwrap();
    let npm = TempDir::new().unwrap();
    let npm_entry = npm
        .path()
        .join("extensions/packages/demo/node_modules/@scope/demo/index.js");
    fs::create_dir_all(npm_entry.parent().unwrap()).unwrap();
    fs::write(&npm_entry, "").unwrap();

    let ids = plugin_ids(&[local.path().join("pkg/index.ts"), npm_entry]);

    assert_eq!(ids[0].0, "demo@local");
    assert_eq!(ids[1].0, "demo@npm");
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
fn ut_npm_entrypoint_resolves_conditional_exports() {
    let root = TempDir::new().unwrap();
    fs::create_dir_all(root.path().join("dist")).unwrap();
    fs::write(root.path().join("dist/index.mjs"), "").unwrap();
    fs::write(
        root.path().join("package.json"),
        r#"{"name":"pkg","exports":{".":{"import":"./dist/index.mjs"}}}"#,
    )
    .unwrap();

    assert_eq!(
        npm_entrypoint(root.path()),
        Some(root.path().join("dist/index.mjs"))
    );
}

#[test]
fn ut_idle_exit_accepts_only_the_configured_range() {
    let _guard = MOUNT_ENV.lock().unwrap();
    // SAFETY: 只有本用例读写该环境变量。
    unsafe { std::env::set_var(IDLE_EXIT_ENV, "120") };
    assert_eq!(idle_exit(), Duration::from_secs(120));
    unsafe { std::env::set_var(IDLE_EXIT_ENV, "5") };
    assert_eq!(idle_exit(), Duration::from_secs(DEFAULT_IDLE_EXIT_SECS));
    unsafe { std::env::remove_var(IDLE_EXIT_ENV) };
    assert_eq!(idle_exit(), Duration::from_secs(DEFAULT_IDLE_EXIT_SECS));
}

#[test]
fn ut_legacy_prefixed_id_is_skipped() {
    let directory = TempDir::new().unwrap();
    let colliding = directory.path().join("plugin-extension:x.ts");
    let ordinary = directory.path().join("demo.ts");
    fs::write(&colliding, "").unwrap();
    fs::write(&ordinary, "").unwrap();

    let ids = plugin_ids(&[colliding, ordinary]);

    assert_eq!(ids.len(), 1);
    assert_eq!(ids[0].0, "demo@local");
}

#[test]
fn ut_disabled_flag_without_legacy_does_not_mount() {
    assert!(!sidecar_required(false, false, false, true));
    assert!(!sidecar_required(false, false, false, false));
}

#[test]
fn ut_disabled_flag_keeps_legacy_extensions() {
    assert!(sidecar_required(false, true, false, false));
    assert!(sidecar_required(false, false, true, false));
}

#[test]
fn ut_plugin_only_extensions_mount_sidecar() {
    assert!(sidecar_required(true, false, false, true));
    assert!(!sidecar_required(true, false, false, false));
}

#[test]
fn ut_missing_tool_runtime_fails_mount() {
    assert!(missing_tool_runtime_is_fatal(true));
    assert!(!missing_tool_runtime_is_fatal(false));
}

#[test]
fn ut_flag_off_without_tool_runtime_keeps_legacy_behavior() {
    // 开关关闭 + 缺少 ToolRuntimeService：旧扩展按原逻辑处理，不算错误。
    assert!(sidecar_required(false, true, false, false));
    assert!(!missing_tool_runtime_is_fatal(false));
}

#[test]
fn ut_profile_without_legacy_targets_does_not_skip_plugin_extensions() {
    // session profile 存在但没有绑定任何旧扩展文件（空 entries 的 all() 为真）：
    // 插件扩展开启时仍要挂载，关闭时才提前返回。
    assert!(!profile_skips_mount(true, true));
    assert!(profile_skips_mount(true, false));
    assert!(!profile_skips_mount(false, false));
}

#[test]
fn ut_feature_is_enabled_by_default() {
    let _guard = MOUNT_ENV.lock().unwrap();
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
fn ut_runtime_entry_availability_follows_the_override() {
    let _guard = MOUNT_ENV.lock().unwrap();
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

#[tokio::test]
async fn ut_mount_publishes_service_for_plugin_only_host() {
    let _guard = MOUNT_ENV.lock().unwrap();
    let directory = TempDir::new().unwrap();
    let entry = directory.path().join("main.ts");
    fs::write(&entry, "").unwrap();
    unsafe { std::env::set_var("CODEAGENT_SIDECAR_RUNTIME", &entry) };
    set_mount_env(None, Some(""));
    let (mut runtime, state) = mountable_host().await;

    mount_extension_sidecar(&mut runtime, &state, directory.path())
        .await
        .unwrap();

    assert!(
        published_service(&runtime),
        "插件-only 主机必须挂载 sidecar 并发布扩展服务"
    );
    unsafe { std::env::remove_var("CODEAGENT_SIDECAR_RUNTIME") };
}

#[tokio::test]
async fn ut_mount_skips_when_disabled_and_no_legacy() {
    let _guard = MOUNT_ENV.lock().unwrap();
    let directory = TempDir::new().unwrap();
    let entry = directory.path().join("main.ts");
    fs::write(&entry, "").unwrap();
    unsafe { std::env::set_var("CODEAGENT_SIDECAR_RUNTIME", &entry) };
    set_mount_env(Some("0"), Some(""));
    let (mut runtime, state) = mountable_host().await;

    mount_extension_sidecar(&mut runtime, &state, directory.path())
        .await
        .unwrap();

    assert!(
        !published_service(&runtime),
        "开关关闭且没有旧扩展时不发布服务"
    );
    unsafe { std::env::remove_var("CODEAGENT_SIDECAR_RUNTIME") };
}

#[tokio::test]
async fn ut_mount_keeps_legacy_when_disabled() {
    let _guard = MOUNT_ENV.lock().unwrap();
    let directory = TempDir::new().unwrap();
    let entry = directory.path().join("main.ts");
    fs::write(&entry, "").unwrap();
    let legacy = directory.path().join("legacy.ts");
    fs::write(&legacy, "").unwrap();
    unsafe { std::env::set_var("CODEAGENT_SIDECAR_RUNTIME", &entry) };
    set_mount_env(Some("0"), Some(legacy.to_str().unwrap()));
    let (mut runtime, state) = mountable_host().await;

    let bridge = mount_extension_sidecar_with_bridge(&mut runtime, &state, directory.path())
        .await
        .unwrap()
        .expect("旧扩展存在时必须挂载 sidecar");

    // 旧扩展仍然登记，但开关关闭时不发布扩展服务。
    assert!(
        bridge
            .registered_plugin_ids()
            .await
            .iter()
            .any(|id| id.contains("legacy")),
        "旧扩展必须进入登记表"
    );
    assert!(!published_service(&runtime));
    unsafe { std::env::remove_var("CODEAGENT_SIDECAR_RUNTIME") };
}

#[tokio::test]
async fn ut_mount_without_tool_runtime_fails_when_enabled() {
    let _guard = MOUNT_ENV.lock().unwrap();
    let directory = TempDir::new().unwrap();
    let entry = directory.path().join("main.ts");
    fs::write(&entry, "").unwrap();
    unsafe { std::env::set_var("CODEAGENT_SIDECAR_RUNTIME", &entry) };
    set_mount_env(None, Some(""));
    let mut runtime = BuiltinRuntime::new();
    mount_sse_bus(&mut runtime).await;
    let state = ServerState::default();

    let error = mount_extension_sidecar(&mut runtime, &state, directory.path())
        .await
        .expect_err("缺少工具运行时且开关开启时必须返回错误");
    assert!(error.to_string().contains("tool runtime"), "{error}");
    assert!(!published_service(&runtime));
    unsafe { std::env::remove_var("CODEAGENT_SIDECAR_RUNTIME") };
}

#[tokio::test]
async fn ut_mount_without_tool_runtime_keeps_legacy_when_disabled() {
    let _guard = MOUNT_ENV.lock().unwrap();
    let directory = TempDir::new().unwrap();
    let entry = directory.path().join("main.ts");
    fs::write(&entry, "").unwrap();
    let legacy = directory.path().join("legacy.ts");
    fs::write(&legacy, "").unwrap();
    unsafe { std::env::set_var("CODEAGENT_SIDECAR_RUNTIME", &entry) };
    set_mount_env(Some("0"), Some(legacy.to_str().unwrap()));
    let mut runtime = BuiltinRuntime::new();
    mount_sse_bus(&mut runtime).await;
    let state = ServerState::default();

    // 没有工具运行时时 sidecar 插件无法挂载；开关关闭只保证不返回错误，
    // 旧扩展也无法装载（与改动前行为一致）。
    let mounted = mount_extension_sidecar_with_bridge(&mut runtime, &state, directory.path())
        .await
        .unwrap();
    assert!(
        mounted.is_none(),
        "缺少工具运行时且开关关闭时不挂载 sidecar"
    );
    assert!(!published_service(&runtime));
    unsafe { std::env::remove_var("CODEAGENT_SIDECAR_RUNTIME") };
}
