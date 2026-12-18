//! 经真实的环境插件验证三个配置环境变量：覆盖生效、非法取值导致启动失败。
//! 期望值来自变更 design.md「Test Design」的映射表。

#[path = "support/mod.rs"]
mod support;

use codeagent_plugin_lightweight_memory_monitor::{
    Factory, LightweightMemoryMonitorPlugin, MemoryMonitorConfig,
};
use codeagent_plugin_observability_service::{CurrentValuesPlugin, Factory as ValuesFactory};
use cordis_plugin_sdk::Runtime;
use lightweight_memory_monitor_contracts::LifecycleTrigger;
use std::time::{Duration, Instant};

async fn runtime() -> Runtime {
    codeagent_plugin_environment_management::ensure_test_environment();
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    ValuesFactory
        .activate(&runtime.context(), CurrentValuesPlugin, None)
        .await
        .unwrap();
    runtime
}

async fn mount(
    runtime: &Runtime,
) -> Result<codeagent_plugin_lightweight_memory_monitor::Activation, std::io::Error> {
    Factory
        .activate(
            &runtime.context(),
            LightweightMemoryMonitorPlugin::default(),
            MemoryMonitorConfig::default(),
        )
        .await
}

async fn wait_for_sample(
    store: &codeagent_plugin_lightweight_memory_monitor::MemorySampleStore,
) -> Instant {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if store.latest().is_some() {
            return Instant::now();
        }
        assert!(Instant::now() < deadline, "no periodic sample was taken");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// SDV for the sampling switch
/// # Brief
/// Set only the sampling switch; the startup boundary is taken, which proves sampling is enabled.
#[tokio::test]
async fn sdv_sampling_switch_enables_sampling() {
    let _environment = support::env::with_variables(Some("true"), None, None);
    let runtime = runtime().await;
    let plugin = LightweightMemoryMonitorPlugin::default();
    let store = plugin.store().clone();
    let activation = Factory
        .activate(&runtime.context(), plugin, MemoryMonitorConfig::default())
        .await
        .unwrap();
    // 启动边界点只在采样启用时采集。
    assert!(store.lifecycle(LifecycleTrigger::Startup).is_some());
    activation.deactivate().await.unwrap();
}

/// SDV for the interval variable
/// # Brief
/// Set the interval to 1 s; a periodic sample appears within 1.2 s.
#[tokio::test]
async fn sdv_interval_variable_controls_the_period() {
    let _environment = support::env::with_variables(Some("true"), Some("1"), None);
    let runtime = runtime().await;
    let mounted = Instant::now();
    let plugin = LightweightMemoryMonitorPlugin::default();
    let store = plugin.store().clone();
    let activation = Factory
        .activate(&runtime.context(), plugin, MemoryMonitorConfig::default())
        .await
        .unwrap();
    let sampled = wait_for_sample(&store).await;
    assert!(sampled.duration_since(mounted) <= Duration::from_millis(1200));
    activation.deactivate().await.unwrap();
}

/// SDV for the host-memory switch
/// # Brief
/// Enable sampling and host memory; periodic samples carry host memory.
#[tokio::test]
async fn sdv_host_memory_variable_enables_host_read() {
    let _environment = support::env::with_variables(Some("true"), Some("1"), Some("true"));
    let runtime = runtime().await;
    let plugin = LightweightMemoryMonitorPlugin::default();
    let store = plugin.store().clone();
    let activation = Factory
        .activate(&runtime.context(), plugin, MemoryMonitorConfig::default())
        .await
        .unwrap();
    wait_for_sample(&store).await;
    assert!(store.latest().is_some_and(|sample| sample.host.is_some()));
    activation.deactivate().await.unwrap();
}

/// SDV for an invalid interval variable
/// # Brief
/// Set the interval to 61, abc and 0 in turn; activation fails each time.
#[tokio::test]
async fn sdv_invalid_interval_variable_fails_activation() {
    let runtime = runtime().await;
    for value in ["61", "abc", "0"] {
        let _environment = support::env::with_variables(Some("true"), Some(value), None);
        let error = mount(&runtime).await.err().expect("activation fails");
        // 激活错误以调试格式携带内部的配置错误名。
        assert!(
            error.to_string().contains("IntervalOutOfRange"),
            "{value}: {error}"
        );
    }
}

/// SDV for an invalid switch variable
/// # Brief
/// Set the sampling switch to yes; activation fails.
#[tokio::test]
async fn sdv_invalid_switch_variable_fails_activation() {
    let _environment = support::env::with_variables(Some("yes"), None, None);
    let runtime = runtime().await;
    let error = mount(&runtime).await.err().expect("activation fails");
    assert!(error.to_string().contains("InvalidSwitch"), "{error}");
}

/// SDV for the default values of the three variables
/// # Brief
/// Unset every variable; the plugin activates without sampling.
#[tokio::test]
async fn sdv_unset_variables_keep_the_design_defaults() {
    let _environment = support::env::clear();
    let runtime = runtime().await;
    let plugin = LightweightMemoryMonitorPlugin::default();
    let store = plugin.store().clone();
    let activation = Factory
        .activate(&runtime.context(), plugin, MemoryMonitorConfig::default())
        .await
        .unwrap();
    assert!(store.lifecycle(LifecycleTrigger::Startup).is_none());
    activation.deactivate().await.unwrap();
}
