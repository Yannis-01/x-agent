//! 经真实的 ITF-I16 组件验证指标的登记、导出、只导出一次、撤销与退役等待。
//! 期望值来自变更 design.md「Test Design」的映射表；Windows 分支在本机运行。

#[path = "support/meter.rs"]
mod meter;
#[path = "support/mod.rs"]
mod support;

use codeagent_plugin_lightweight_memory_monitor::{
    Factory, LightweightMemoryMonitorPlugin, MemoryMonitorConfig, MemorySampleStore,
};
use codeagent_plugin_observability_service::{CurrentValuesPlugin, Factory as ValuesFactory};
use cordis_plugin_sdk::{InjectSpec, Plugin, PluginRunContext, ResourceError, Runtime};
use core_runtime_services::{LaunchContextService, LaunchMode};
use observability_service_contracts::services::CurrentValueRegistrationService;
use opentelemetry_sdk::metrics::data::ResourceMetrics;
use std::{convert::Infallible, sync::Arc, time::Duration};

/// 发布指定启动方式的测试插件；启动方式随挂载配置传入。
struct Launch;

impl Plugin for Launch {
    type Config = LaunchMode;
    type Input = LaunchMode;
    type PrepareError = Infallible;
    type ApplyError = ResourceError;

    fn name(&self) -> &str {
        "test.lightweight_memory_monitor.launch"
    }

    fn prepare(&self, mode: Self::Config) -> Result<Self::Input, Infallible> {
        Ok(mode)
    }

    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none()
    }

    async fn apply(
        &self,
        context: PluginRunContext,
        mode: &Self::Input,
    ) -> Result<(), ResourceError> {
        context.provide(Arc::new(LaunchContextService::for_mode(*mode)))?;
        Ok(())
    }
}

/// 登记数、活跃登记数的读取。
fn live_registrations(runtime: &Runtime) -> usize {
    runtime
        .context()
        .get::<CurrentValueRegistrationService>()
        .unwrap()
        .call(|service, _| service.stats())
        .unwrap()
        .live_registrations
}

/// 一次导出采集里某项指标的全部数据点。
fn exported(metrics: &ResourceMetrics, name: &str) -> (String, Vec<meter::ExportedPoint>) {
    meter::points(metrics, name)
}

fn values(metrics: &ResourceMetrics, name: &str) -> Vec<f64> {
    exported(metrics, name)
        .1
        .iter()
        .map(|point| point.value)
        .collect()
}

fn attributes(metrics: &ResourceMetrics, name: &str) -> Vec<Vec<(String, String)>> {
    exported(metrics, name)
        .1
        .into_iter()
        .map(|point| point.attributes)
        .collect()
}

fn attribute<'a>(attributes: &'a [(String, String)], key: &str) -> Option<&'a str> {
    attributes
        .iter()
        .find(|(name, _)| name == key)
        .map(|(_, value)| value.as_str())
}

/// 四项边界点指标的名字。
const LIFECYCLE: [&str; 4] = [
    "codeagent.process.memory.lifecycle.bytes",
    "codeagent.process.sessions.lifecycle.active",
    "codeagent.process.memory.lifecycle.page_faults",
    "codeagent.process.uptime.seconds",
];

/// 七项指标的名字。
const ALL: [&str; 7] = [
    "codeagent.process.memory.bytes",
    "codeagent.process.sessions.active",
    "codeagent.process.memory.page_faults",
    "codeagent.process.memory.lifecycle.bytes",
    "codeagent.process.sessions.lifecycle.active",
    "codeagent.process.memory.lifecycle.page_faults",
    "codeagent.process.uptime.seconds",
];

struct Mounted {
    runtime: Runtime,
    activation: codeagent_plugin_lightweight_memory_monitor::Activation,
    store: MemorySampleStore,
}

async fn mount(
    meter: Option<opentelemetry::metrics::Meter>,
    launch: Option<LaunchMode>,
) -> Mounted {
    codeagent_plugin_environment_management::ensure_test_environment();
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let context = runtime.context();
    ValuesFactory
        .activate(&context, CurrentValuesPlugin, meter)
        .await
        .unwrap();
    if let Some(mode) = launch {
        context.plugin(Launch, mode).await.unwrap();
    }
    let plugin = LightweightMemoryMonitorPlugin::default();
    let store = plugin.store().clone();
    let activation = Factory
        .activate(&context, plugin, MemoryMonitorConfig::default())
        .await
        .unwrap();
    Mounted {
        runtime,
        activation,
        store,
    }
}

async fn wait_for_sample(store: &MemorySampleStore) {
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while store.latest().is_none() {
        assert!(
            std::time::Instant::now() < deadline,
            "no periodic sample was taken"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// SDV for the registration count
/// # Brief
/// Enable sampling and count the registrations added by the plugin.
#[tokio::test]
async fn sdv_sampling_enables_seven_gauge_registrations() {
    let _environment = support::env::with_variables(Some("true"), None, None);
    let fixture = meter::MeterFixture::new();
    let mounted = mount(Some(fixture.meter()), None).await;
    assert_eq!(7, live_registrations(&mounted.runtime));
    mounted.activation.deactivate().await.unwrap();
}

/// SDV for a disabled sampler
/// # Brief
/// Leave sampling disabled; the plugin adds no registration.
#[tokio::test]
async fn sdv_disabled_sampling_registers_no_metric() {
    let _environment = support::env::clear();
    let fixture = meter::MeterFixture::new();
    let mounted = mount(Some(fixture.meter()), None).await;
    assert_eq!(0, live_registrations(&mounted.runtime));
    mounted.activation.deactivate().await.unwrap();
}

/// SDV for the first collection
/// # Brief
/// Collect right after activation and before the first periodic sample; no periodic metric has a point.
#[tokio::test]
async fn sdv_no_points_before_the_first_sample() {
    let _environment = support::env::with_variables(Some("true"), None, None);
    let fixture = meter::MeterFixture::new();
    let mounted = mount(Some(fixture.meter()), None).await;
    let collected = fixture.collect();
    for name in ALL.iter().take(3) {
        assert!(values(&collected, name).is_empty(), "{name}");
    }
    // 退役时再采集一次，让退出边界点被导出；否则插件会按设计等待到采样间隔的上限。
    let retirement = tokio::spawn(mounted.activation.deactivate());
    tokio::time::sleep(Duration::from_millis(100)).await;
    fixture.collect();
    tokio::time::timeout(Duration::from_secs(5), retirement)
        .await
        .expect("retirement finishes once the shutdown boundary was exported")
        .unwrap()
        .unwrap();
}

/// SDV for the periodic points on Windows
/// # Brief
/// Collect after a periodic sample; memory has three typed points, page faults one point, both tagged with the role.
#[cfg(target_os = "windows")]
#[tokio::test]
async fn sdv_periodic_points_follow_the_platform_table() {
    let _environment = support::env::with_variables(Some("true"), Some("1"), None);
    let fixture = meter::MeterFixture::new();
    let mounted = mount(Some(fixture.meter()), None).await;
    wait_for_sample(&mounted.store).await;
    let collected = fixture.collect();
    let (unit, memory) = exported(&collected, "codeagent.process.memory.bytes");
    assert_eq!("By", unit);
    assert_eq!(3, memory.len());
    let mut types: Vec<&str> = memory
        .iter()
        .filter_map(|point| attribute(&point.attributes, "memory_type"))
        .collect();
    types.sort_unstable();
    assert_eq!(["peak_rss", "rss", "virtual"], types.as_slice());
    assert!(memory.iter().all(
        |point| attribute(&point.attributes, "runtime") == Some("rust")
            && attribute(&point.attributes, "role") == Some("server")
    ));
    let (unit, faults) = exported(&collected, "codeagent.process.memory.page_faults");
    assert_eq!("{fault}", unit);
    assert_eq!(1, faults.len());
    assert_eq!(
        None,
        attribute(&faults[0].attributes, "system.paging.fault.type")
    );
    mounted.activation.deactivate().await.unwrap();
}

/// SDV for the role of a non-interactive launch
/// # Brief
/// Publish the non-interactive launch mode; the periodic points carry the headless role.
#[tokio::test]
async fn sdv_exported_role_is_headless_for_non_interactive_cli() {
    let _environment = support::env::with_variables(Some("true"), Some("1"), None);
    let fixture = meter::MeterFixture::new();
    let mounted = mount(Some(fixture.meter()), Some(LaunchMode::NonInteractiveCli)).await;
    wait_for_sample(&mounted.store).await;
    let collected = fixture.collect();
    let memory = attributes(&collected, "codeagent.process.memory.bytes");
    assert!(!memory.is_empty());
    assert!(
        memory
            .iter()
            .all(|point| attribute(point, "role") == Some("headless"))
    );
    mounted.activation.deactivate().await.unwrap();
}

/// SDV for exporting the startup boundary once
/// # Brief
/// Collect twice after activation; the startup points appear in the first collection only.
#[tokio::test]
async fn sdv_startup_boundary_is_exported_once() {
    let _environment = support::env::with_variables(Some("true"), None, None);
    let fixture = meter::MeterFixture::new();
    let mounted = mount(Some(fixture.meter()), None).await;
    let first = fixture.collect();
    let (unit, bytes) = exported(&first, "codeagent.process.memory.lifecycle.bytes");
    assert_eq!("By", unit);
    assert_eq!(3, bytes.len());
    assert!(
        bytes
            .iter()
            .all(|point| attribute(&point.attributes, "trigger") == Some("startup"))
    );
    let (unit, uptime) = exported(&first, "codeagent.process.uptime.seconds");
    assert_eq!("s", unit);
    assert_eq!(1, uptime.len());
    assert_eq!(Some("startup"), attribute(&uptime[0].attributes, "trigger"));
    let second = fixture.collect();
    for name in LIFECYCLE {
        assert!(values(&second, name).is_empty(), "{name}");
    }
    // 退役时再采集一次，让退出边界点被导出；否则插件会按设计等待到采样间隔的上限。
    let retirement = tokio::spawn(mounted.activation.deactivate());
    tokio::time::sleep(Duration::from_millis(100)).await;
    fixture.collect();
    tokio::time::timeout(Duration::from_secs(5), retirement)
        .await
        .expect("retirement finishes once the shutdown boundary was exported")
        .unwrap()
        .unwrap();
}

/// SDV for exporting the shutdown boundary
/// # Brief
/// Stop the plugin and collect while it retires; the shutdown points are exported and its uptime is not smaller.
#[tokio::test]
async fn sdv_shutdown_boundary_is_exported_before_retirement() {
    let _environment = support::env::with_variables(Some("true"), Some("1"), None);
    let fixture = meter::MeterFixture::new();
    let mounted = mount(Some(fixture.meter()), None).await;
    let startup = values(&fixture.collect(), "codeagent.process.uptime.seconds")[0];
    let retirement = tokio::spawn(mounted.activation.deactivate());
    tokio::time::sleep(Duration::from_millis(150)).await;
    let during = fixture.collect();
    let shutdown = values(&during, "codeagent.process.uptime.seconds");
    assert_eq!(1, shutdown.len());
    assert!(shutdown[0] >= startup);
    assert_eq!(
        Some("shutdown"),
        attribute(
            &attributes(&during, "codeagent.process.uptime.seconds")[0],
            "trigger"
        )
    );
    tokio::time::timeout(Duration::from_secs(5), retirement)
        .await
        .expect("retirement finishes once the boundary was exported")
        .unwrap()
        .unwrap();
}

/// SDV for retiring without an export meter
/// # Brief
/// Mount the registration component without a meter; retirement does not wait for an export.
#[tokio::test]
async fn sdv_retirement_does_not_wait_without_export_meter() {
    let _environment = support::env::with_variables(Some("true"), None, None);
    let mounted = mount(None, None).await;
    let started = std::time::Instant::now();
    tokio::time::timeout(Duration::from_secs(2), mounted.activation.deactivate())
        .await
        .expect("retirement does not wait")
        .unwrap();
    assert!(started.elapsed() < Duration::from_secs(2));
    assert!(
        mounted
            .store
            .lifecycle(lightweight_memory_monitor_contracts::LifecycleTrigger::Shutdown)
            .is_some()
    );
}

/// SDV for revoking the registrations
/// # Brief
/// Stop the plugin; its registrations are revoked.
#[tokio::test]
async fn sdv_registrations_are_revoked_on_retirement() {
    let _environment = support::env::with_variables(Some("true"), None, None);
    let fixture = meter::MeterFixture::new();
    let mounted = mount(Some(fixture.meter()), None).await;
    assert_eq!(7, live_registrations(&mounted.runtime));
    mounted.activation.deactivate().await.unwrap();
    assert_eq!(0, live_registrations(&mounted.runtime));
}
