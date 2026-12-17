//! 挂载真实的轻量内存监控插件，核对采样开关、边界点、退役与代次隔离。
//! 期望值来自变更 design.md「Test Design」的映射表。

use crate::support::env;
use codeagent_plugin_lightweight_memory_monitor::{
    Activation, ConfigError, Factory, LightweightMemoryMonitorPlugin, MemoryMonitorConfig,
    MemorySampleStore,
};
use codeagent_plugin_observability_service::{CurrentValuesPlugin, Factory as ValuesFactory};
use cordis_plugin_sdk::{Context, InjectSpec, Plugin, PluginRunContext, ResourceError, Runtime};
use lightweight_memory_monitor_contracts::LifecycleTrigger;
use lightweight_memory_monitor_contracts::services::MemorySamplingService;
use observability_service_contracts::services::CurrentValueRegistrationService;
use observability_service_contracts::{
    CurrentValueStats, CurrentValues, Registration, RegistrationError,
};
use std::{convert::Infallible, sync::Arc, time::Duration};

/// 一个把当前值登记服务替换为“一律拒绝”的提供方的测试插件。
struct Rejecting;

impl Plugin for Rejecting {
    type Config = ();
    type Input = ();
    type PrepareError = Infallible;
    type ApplyError = ResourceError;

    fn name(&self) -> &str {
        "test.lightweight_memory_monitor.rejecting_values"
    }

    fn prepare(&self, _: ()) -> Result<(), Infallible> {
        Ok(())
    }

    fn inject(&self, _: &()) -> InjectSpec {
        InjectSpec::none()
    }

    async fn apply(&self, context: PluginRunContext, _: &()) -> Result<(), ResourceError> {
        context.provide(Arc::new(CurrentValueRegistrationService::new(Reject)))?;
        Ok(())
    }
}

struct Reject;

impl CurrentValues for Reject {
    fn register_gauge(
        &self,
        _caller: &Context,
        _metric: observability_service_contracts::registry::MetricId,
        _dimensions: &[observability_service_contracts::registry::AttributeId],
        _callback: observability_service_contracts::CurrentValueCallback,
    ) -> Result<Registration, RegistrationError> {
        Err(RegistrationError::Capacity)
    }

    fn register_up_down_counter(
        &self,
        _caller: &Context,
        _metric: observability_service_contracts::registry::MetricId,
        _dimensions: &[observability_service_contracts::registry::AttributeId],
        _callback: observability_service_contracts::CurrentValueCallback,
    ) -> Result<Registration, RegistrationError> {
        Err(RegistrationError::Capacity)
    }

    fn stats(&self) -> CurrentValueStats {
        CurrentValueStats::default()
    }
}

/// 启用采样的环境变量取值：采样开启、间隔 1 秒。
fn sampling() -> env::Guard {
    env::with_variables(Some("true"), Some("1"), None)
}

/// 取得样本查询服务的所有权副本；挂载失败时为空。
fn service(context: &Context) -> Option<Arc<MemorySamplingService>> {
    context
        .get::<MemorySamplingService>()
        .ok()
        .map(|service| (*service.trace(context.clone()).original()).clone())
}

async fn runtime() -> Runtime {
    codeagent_plugin_environment_management::ensure_test_environment();
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    ValuesFactory
        .activate(&runtime.context(), CurrentValuesPlugin, None)
        .await
        .unwrap();
    runtime
}

async fn mount(runtime: &Runtime) -> (Activation, MemorySampleStore) {
    let plugin = LightweightMemoryMonitorPlugin::default();
    let store = plugin.store().clone();
    let activation = Factory
        .activate(&runtime.context(), plugin, MemoryMonitorConfig::default())
        .await
        .unwrap();
    (activation, store)
}

async fn wait_for_sample(store: &MemorySampleStore) {
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while store.latest().is_none() {
        assert!(
            std::time::Instant::now() < deadline,
            "no periodic sample was taken"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// SDV for a disabled sampler
/// # Brief
/// Mount the plugin with every variable unset; the service is published, empty, and no reader runs.
#[tokio::test]
async fn sdv_disabled_sampling_publishes_empty_service_without_reading() {
    let _environment = env::clear();
    let runtime = runtime().await;
    let (activation, store) = mount(&runtime).await;
    let service = service(&runtime.context()).expect("the sample service is published");
    assert_eq!(None, service.latest());
    assert_eq!(None, service.lifecycle(LifecycleTrigger::Startup));
    assert_eq!(None, service.lifecycle(LifecycleTrigger::Shutdown));
    assert_eq!(None, store.latest());
    activation.deactivate().await.unwrap();
}

/// SDV for an enabled sampler
/// # Brief
/// Enable sampling with a 1 s interval and host memory; the startup boundary exists at once and a periodic sample follows.
#[tokio::test]
async fn sdv_enabled_sampling_publishes_startup_boundary_and_periodic_samples() {
    let _environment = env::with_variables(Some("true"), Some("1"), Some("true"));
    let runtime = runtime().await;
    let (activation, store) = mount(&runtime).await;
    let startup = store
        .lifecycle(LifecycleTrigger::Startup)
        .expect("the startup boundary is taken at activation");
    assert_eq!(LifecycleTrigger::Startup, startup.trigger);
    let startup_taken_at = startup.taken_at;
    wait_for_sample(&store).await;
    let sample = store.latest().unwrap();
    assert!(sample.seq >= 1);
    assert!(sample.self_memory.is_some_and(|memory| memory.resident > 0));
    let host = sample.host.expect("host memory is enabled");
    assert!(host.total >= host.available);
    // 未挂载未结束操作清单服务：样本只因活跃会话数缺席而不完整。
    assert!(sample.active_sessions.is_none());
    assert!(sample.incomplete);
    tokio::time::sleep(Duration::from_millis(1100)).await;
    assert_eq!(
        Some(startup_taken_at),
        store
            .lifecycle(LifecycleTrigger::Startup)
            .map(|sample| sample.taken_at)
    );
    activation.deactivate().await.unwrap();
}

/// SDV for a disabled host-memory read
/// # Brief
/// Enable sampling without the host-memory variable; samples carry no host memory.
#[tokio::test]
async fn sdv_host_memory_can_be_disabled() {
    let _environment = env::with_variables(Some("true"), Some("1"), None);
    let runtime = runtime().await;
    let (activation, store) = mount(&runtime).await;
    wait_for_sample(&store).await;
    assert_eq!(None, store.latest().and_then(|sample| sample.host));
    activation.deactivate().await.unwrap();
}

/// SDV for retirement
/// # Brief
/// Stop the plugin after a sample; the shutdown boundary is taken once and the service stops accepting queries.
#[tokio::test]
async fn sdv_retirement_collects_shutdown_boundary_once_and_rejects_queries() {
    let _environment = sampling();
    let runtime = runtime().await;
    let (activation, store) = mount(&runtime).await;
    let service = service(&runtime.context()).expect("the sample service is published");
    wait_for_sample(&store).await;
    activation.deactivate().await.unwrap();
    let shutdown = store
        .lifecycle(LifecycleTrigger::Shutdown)
        .expect("the shutdown boundary is taken at retirement");
    assert_eq!(LifecycleTrigger::Shutdown, shutdown.trigger);
    assert!(service.latest().is_none());
    assert!(service.lifecycle(LifecycleTrigger::Shutdown).is_none());
    assert!(store.latest().is_some());
    let startup = store
        .lifecycle(LifecycleTrigger::Startup)
        .expect("the startup boundary was taken at activation");
    let (Some(start), Some(stop)) = (startup.uptime_seconds, shutdown.uptime_seconds) else {
        panic!("both boundaries carry an uptime");
    };
    assert!(stop >= start);
}

/// SDV for generation isolation
/// # Brief
/// Retire one instance and mount another; the new instance starts with an empty history while the old one keeps its samples.
#[tokio::test]
async fn sdv_remount_uses_a_fresh_store() {
    let _environment = sampling();
    let runtime = runtime().await;
    let (first, first_store) = mount(&runtime).await;
    wait_for_sample(&first_store).await;
    first.deactivate().await.unwrap();
    let (_second, second_store) = mount(&runtime).await;
    let first_taken_at = first_store.latest().map(|sample| sample.taken_at);
    assert!(
        second_store
            .lifecycle(LifecycleTrigger::Startup)
            .and_then(|sample| sample
                .taken_at
                .duration_since(first_taken_at.unwrap_or(std::time::UNIX_EPOCH))
                .ok())
            .is_some_and(|later| later > Duration::ZERO)
    );
    assert_eq!(None, second_store.latest());
    assert!(first_store.latest().is_some());
}

/// SDV for a rejected registration
/// # Brief
/// Publish a registration service that rejects every request; the plugin does not activate while sampling is enabled.
#[tokio::test]
async fn sdv_rejected_registration_fails_activation() {
    let _environment = sampling();
    codeagent_plugin_environment_management::ensure_test_environment();
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    runtime.context().plugin(Rejecting, ()).await.unwrap();
    let error = Factory
        .activate(
            &runtime.context(),
            LightweightMemoryMonitorPlugin::default(),
            MemoryMonitorConfig::default(),
        )
        .await
        .err()
        .expect("registration is rejected");
    assert!(error.to_string().contains("Capacity"), "{error}");
}

/// SDV for the interval boundaries
/// # Brief
/// Prepare the plugin with intervals of exactly 1 s and 60 s; both are accepted.
#[test]
fn sdv_interval_boundaries_are_accepted() {
    for seconds in [1, 60] {
        LightweightMemoryMonitorPlugin::default()
            .prepare(MemoryMonitorConfig {
                sampling_interval: Duration::from_secs(seconds),
                ..MemoryMonitorConfig::default()
            })
            .unwrap();
    }
}

/// SDV for an interval below the range
/// # Brief
/// Prepare the plugin with a 999 ms interval; preparation fails with the interval error.
#[test]
fn sdv_interval_below_one_second_is_rejected() {
    let error = LightweightMemoryMonitorPlugin::default()
        .prepare(MemoryMonitorConfig {
            sampling_interval: Duration::from_millis(999),
            ..MemoryMonitorConfig::default()
        })
        .unwrap_err();
    assert_eq!(ConfigError::IntervalOutOfRange, error);
}

/// SDV for an interval above the range
/// # Brief
/// Prepare the plugin with an interval of 60 s and 1 ms; preparation fails with the interval error.
#[test]
fn sdv_interval_above_sixty_seconds_is_rejected() {
    let error = LightweightMemoryMonitorPlugin::default()
        .prepare(MemoryMonitorConfig {
            sampling_interval: Duration::from_secs(60) + Duration::from_millis(1),
            ..MemoryMonitorConfig::default()
        })
        .unwrap_err();
    assert_eq!(ConfigError::IntervalOutOfRange, error);
}
