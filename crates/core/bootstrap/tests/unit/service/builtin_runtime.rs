use super::{BuiltinRuntime, initialize};
use codeagent_plugin_otel_telemetry::PLUGIN_ID;
use cordis_rs::FiberState;
use core_contracts::PluginId;
use core_runtime_services::LaunchMode;
use std::{env, process::Command};

#[tokio::test]
async fn otel_telemetry_follows_host_lifetime() {
    // 每个进程独立配置，不改并行测试共用的环境，也不继承开发机的导出地址或凭据。
    const CASE: &str = "CODEAGENT_TEST_OTEL_MODE";
    let Ok(mode) = env::var(CASE) else {
        for mode in ["default", "invalid", "enabled"] {
            let mut child = Command::new(env::current_exe().unwrap());
            child
                .args([
                    "--exact",
                    "service::builtin_runtime::tests::otel_telemetry_follows_host_lifetime",
                ])
                .env(CASE, mode);
            for (name, _) in env::vars_os() {
                let key = name.to_string_lossy().to_ascii_uppercase();
                if key.starts_with("CODEAGENT_OTEL_") {
                    child.env_remove(name);
                }
            }
            child.env(
                "CODEAGENT_OTEL_TRACES_ENDPOINT",
                "http://127.0.0.1:4318/v1/traces",
            );
            if mode == "invalid" {
                child.env("CODEAGENT_OTEL_HEADERS", "{invalid");
            }
            if mode != "default" {
                child.env("CODEAGENT_OTEL_ENABLED", "true");
            }
            let output = child.output().unwrap();
            assert!(output.status.success(), "{mode}: {output:?}");
            assert!(String::from_utf8_lossy(&output.stdout).contains("1 passed"));
        }
        return;
    };

    let directory = tempfile::tempdir().unwrap();
    let mut runtime = BuiltinRuntime::new();
    initialize(&mut runtime, directory.path(), LaunchMode::Interactive)
        .await
        .unwrap();
    let id = PluginId::from(PLUGIN_ID);
    assert_eq!(
        runtime.settled_state(&id).await.unwrap(),
        (mode == "enabled").then_some(FiberState::Active)
    );
    if mode == "enabled" {
        // 重复挂载被拒绝时，不得一并卸掉已工作的插件。
        super::mount_otel_telemetry(&mut runtime).await;
        assert_eq!(
            runtime.settled_state(&id).await.unwrap(),
            Some(FiberState::Active)
        );
    }
    runtime.shutdown().await.unwrap();
    assert_eq!(runtime.settled_state(&id).await.unwrap(), None);
}
