use super::{BuiltinRuntime, initialize, mount_environment_and_observers, mount_optional};
use codeagent_plugin_otel_telemetry::{Factory, PLUGIN_ID};
use cordis_rs::{FiberState, InjectSpec, Plugin, PluginRunContext};
use core_contracts::PluginId;
use core_runtime_services::LaunchMode;
use std::{env, process::Command};

#[tokio::test]
async fn otel_telemetry_follows_host_lifetime() {
    // 每个进程独立配置，不改并行测试共用的环境，也不继承开发机的导出地址或凭据。
    const CASE: &str = "CODEAGENT_TEST_OTEL_MODE";
    let Ok(mode) = env::var(CASE) else {
        for mode in ["default", "disabled", "invalid", "enabled"] {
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
            if mode == "disabled" {
                child.env("CODEAGENT_OTEL_ENABLED", "false");
            } else if mode != "default" {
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
    initialize(
        &mut runtime,
        directory.path(),
        LaunchMode::Interactive,
        None,
    )
    .await
    .unwrap();
    let id = PluginId::from(PLUGIN_ID);
    assert_eq!(runtime.settled_state(&id).await.unwrap(), None);
    assert!(Factory.registration().is_none());
    mount_environment_and_observers(&mut runtime).await.unwrap();
    assert_eq!(
        runtime.settled_state(&id).await.unwrap(),
        (mode == "enabled").then_some(FiberState::Active)
    );
    if mode == "enabled" {
        // 重复挂载被拒绝时，不得一并卸掉已工作的插件。
        mount_optional(&mut runtime, Factory.registration()).await;
        assert_eq!(
            runtime.settled_state(&id).await.unwrap(),
            Some(FiberState::Active)
        );
    }
    let health = runtime.health_observer().snapshot();
    assert_eq!(health.pending_fibers, 0);
    assert_eq!(health.unavailable_fibers, 0);
    assert_eq!(health.transitioning_fibers, 0);
    runtime.shutdown().await.unwrap();
    assert_eq!(runtime.settled_state(&id).await.unwrap(), None);
    assert!(Factory.registration().is_none());
}

struct OptionalObserver;

impl Plugin for OptionalObserver {
    type Config = bool;
    type Input = bool;
    type PrepareError = std::convert::Infallible;
    type ApplyError = std::io::Error;

    fn name(&self) -> &str {
        "test.optional_observer"
    }

    fn prepare(&self, pending: bool) -> Result<bool, Self::PrepareError> {
        Ok(pending)
    }

    fn inject(&self, pending: &bool) -> InjectSpec {
        if *pending {
            InjectSpec::none().require::<core_runtime_services::LaunchContextService>()
        } else {
            InjectSpec::none()
        }
    }

    async fn apply(&self, _: PluginRunContext, _: &bool) -> std::io::Result<()> {
        Err(std::io::Error::other("simulated initialization failure"))
    }
}

#[tokio::test]
async fn optional_observers_leave_no_unhealthy_fiber_on_pending_or_failed_startup() {
    let mut runtime = BuiltinRuntime::new();
    let id = PluginId::from(OptionalObserver.name());
    for pending in [true, false] {
        mount_optional(&mut runtime, Some((OptionalObserver, pending))).await;
        assert_eq!(runtime.settled_state(&id).await.unwrap(), None);
        let health = runtime.health_observer().snapshot();
        assert_eq!(health.pending_fibers, 0);
        assert_eq!(health.unavailable_fibers, 0);
        assert_eq!(health.active_fibers, 0);
        assert_eq!(health.transitioning_fibers, 0);
    }
    runtime.shutdown().await.unwrap();
}
