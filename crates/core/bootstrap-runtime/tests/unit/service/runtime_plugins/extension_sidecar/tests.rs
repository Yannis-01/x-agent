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
    // 旧扩展的发现通过环境服务读取覆盖变量；它需要宿主先挂载环境管理。
    runtime
        .mount_service::<_, codeagent_plugin_environment_management::EnvironmentProvider>(
            codeagent_plugin_environment_management::EnvironmentManagementPlugin,
            codeagent_plugin_environment_management::EnvironmentManagementPlugin::process_config(),
        )
        .await
        .unwrap();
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

fn set_mount_env(legacy: Option<&str>) {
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
fn ut_plugin_only_extensions_mount_sidecar() {
    assert!(sidecar_required(false, false, true));
    assert!(!sidecar_required(false, false, false));
}
#[test]
fn ut_legacy_extensions_mount_sidecar() {
    assert!(sidecar_required(true, false, false));
    assert!(sidecar_required(false, true, false));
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
    set_mount_env(Some(""));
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
async fn ut_mount_keeps_legacy_extensions() {
    let _guard = MOUNT_ENV.lock().unwrap();
    let directory = TempDir::new().unwrap();
    let entry = directory.path().join("main.ts");
    fs::write(&entry, "").unwrap();
    let legacy = directory.path().join("legacy.ts");
    fs::write(&legacy, "").unwrap();
    unsafe { std::env::set_var("CODEAGENT_SIDECAR_RUNTIME", &entry) };
    set_mount_env(Some(legacy.to_str().unwrap()));
    let (mut runtime, state) = mountable_host().await;

    let bridge = mount_extension_sidecar_with_bridge(&mut runtime, &state, directory.path())
        .await
        .unwrap()
        .expect("旧扩展存在时必须挂载 sidecar");

    assert!(
        bridge
            .registered_plugin_ids()
            .await
            .iter()
            .any(|id| id.contains("legacy")),
        "旧扩展必须进入登记表"
    );
    assert!(published_service(&runtime));
    unsafe { std::env::remove_var("CODEAGENT_SIDECAR_RUNTIME") };
}
#[tokio::test]
async fn ut_mount_without_tool_runtime_fails() {
    let _guard = MOUNT_ENV.lock().unwrap();
    let directory = TempDir::new().unwrap();
    let entry = directory.path().join("main.ts");
    fs::write(&entry, "").unwrap();
    unsafe { std::env::set_var("CODEAGENT_SIDECAR_RUNTIME", &entry) };
    set_mount_env(Some(""));
    let mut runtime = BuiltinRuntime::new();
    mount_sse_bus(&mut runtime).await;
    let state = ServerState::default();

    let error = mount_extension_sidecar(&mut runtime, &state, directory.path())
        .await
        .expect_err("缺少工具运行时必须返回错误");
    assert!(error.to_string().contains("tool runtime"), "{error}");
    assert!(!published_service(&runtime));
    unsafe { std::env::remove_var("CODEAGENT_SIDECAR_RUNTIME") };
}

#[test]
fn sidecar_diagnostics_exclude_invalid_config_and_metadata_paths() {
    let directory = TempDir::new().unwrap();
    let blocked = directory.path().join("private-directory");
    fs::write(&blocked, "not a directory").unwrap();
    let logs = crate::tests::diagnostic_logs::capture(|| {
        let invalid = std::ffi::OsStr::new("https://private.invalid/?token=private-token");
        let fallback = idle_exit_from(Some(invalid));
        assert_eq!(fallback, Duration::from_secs(DEFAULT_IDLE_EXIT_SECS));
        let entries = [("private-id".to_owned(), blocked.join("private.ts"))];
        assert_eq!(touch_extension_meta(&entries, &blocked), ["first"]);
    });
    assert_eq!(logs.len(), 2);
    assert_eq!(logs[0]["fields"]["default_secs"], DEFAULT_IDLE_EXIT_SECS);
    assert_eq!(logs[0]["fields"]["error.type"], "invalid_idle_exit");
    assert_eq!(
        logs[1]["fields"]["message"],
        "extension metadata write failed"
    );
    for event in logs {
        assert_eq!(event["target"], LOG_TARGET);
        assert!(event["fields"]["error.type"].is_string());
        assert!(!event.to_string().contains("private"));
    }
}
