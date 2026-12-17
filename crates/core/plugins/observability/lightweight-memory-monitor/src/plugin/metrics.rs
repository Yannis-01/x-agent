//! 指标登记：经 ITF-I16 登记 7 项 Observable Gauge 的回调，每项指标一份。
//! 回调在每个导出周期同步执行，只读样本存储，不加锁、不做 I/O；提交失败时以错误结束，
//! 由 `observability_service` 丢弃本周期该登记的数据点并计数。本模块不写日志。

use crate::store::{LifecycleMetric, MemorySampleStore};
use cordis_plugin_sdk::PluginRunContext;
use core_runtime_services::LaunchMode;
use lightweight_memory_monitor_contracts::LifecycleTrigger;
use observability_service_contracts::registry::{AttributeId, MetricId};
use observability_service_contracts::services::CurrentValueRegistrationService;
use observability_service_contracts::{
    AttributeValue, CallbackError, CurrentValue, CurrentValueCallback, Registration,
    RegistrationError, ValueObserver,
};
use std::{borrow::Cow, sync::Arc};

/// `runtime` 属性的唯一登记取值。
const RUNTIME: &str = "rust";

/// 进程角色属性的取值：一次性非交互命令行启动为 `headless`，其余启动方式都是常驻后端，为 `server`。
pub(crate) fn role_for(mode: LaunchMode) -> &'static str {
    match mode {
        LaunchMode::NonInteractiveCli => "headless",
        LaunchMode::Interactive => "server",
    }
}

fn text(value: &'static str) -> AttributeValue {
    AttributeValue::Text(Cow::Borrowed(value))
}

fn trigger_value(trigger: LifecycleTrigger) -> &'static str {
    match trigger {
        LifecycleTrigger::Startup => "startup",
        LifecycleTrigger::Shutdown => "shutdown",
    }
}

/// 一次回调的提交结果。
type Submitted = Result<(), CallbackError>;

fn submit(
    observer: &mut dyn ValueObserver,
    points: Vec<(CurrentValue, Vec<AttributeValue>)>,
) -> Submitted {
    for (value, dimensions) in points {
        observer.observe(value, &dimensions)?;
    }
    Ok(())
}

fn memory_points(
    memory: &lightweight_memory_monitor_contracts::SelfMemory,
    dimensions: impl Fn(&'static str) -> Vec<AttributeValue>,
) -> Vec<(CurrentValue, Vec<AttributeValue>)> {
    [
        Some(memory.resident),
        memory.resident_peak,
        Some(memory.virtual_size),
    ]
    .into_iter()
    .zip(["rss", "peak_rss", "virtual"])
    .filter_map(|(bytes, memory_type)| {
        bytes.map(|bytes| (CurrentValue::U64(bytes), dimensions(memory_type)))
    })
    .collect()
}

/// 周期指标：进程内存，按内存类型各一个点。
pub(crate) fn bytes_callback(store: MemorySampleStore, role: &'static str) -> CurrentValueCallback {
    Arc::new(move |observer| {
        store.mark_collected();
        let Some(memory) = store.latest().and_then(|sample| sample.self_memory) else {
            return Ok(());
        };
        let points = memory_points(&memory, |memory_type| {
            vec![text(memory_type), text(RUNTIME), text(role)]
        });
        submit(observer, points)
    })
}

/// 周期指标：当前活跃会话数。
pub(crate) fn sessions_callback(
    store: MemorySampleStore,
    role: &'static str,
) -> CurrentValueCallback {
    Arc::new(move |observer| {
        store.mark_collected();
        let points = store
            .latest()
            .and_then(|sample| sample.active_sessions)
            .map(|sessions| vec![(CurrentValue::U64(sessions), vec![text(RUNTIME), text(role)])])
            .unwrap_or_default();
        submit(observer, points)
    })
}

/// 周期指标：缺页次数的汇总值。
pub(crate) fn faults_callback(
    store: MemorySampleStore,
    role: &'static str,
) -> CurrentValueCallback {
    Arc::new(move |observer| {
        store.mark_collected();
        let points = store
            .latest()
            .and_then(|sample| sample.self_memory)
            .and_then(|memory| memory.faults_total)
            .map(|total| vec![(CurrentValue::U64(total), vec![text(RUNTIME), text(role)])])
            .unwrap_or_default();
        submit(observer, points)
    })
}

/// 边界点指标：读取等待导出的边界点（启动或退出）并提交这项指标的数据点，触发点取自样本本身。
/// 每项指标对每个边界点各导出一次；四项指标都导出后，这个边界点不再等待导出。
/// 退出边界点导出完成时通知退役等待。
pub(crate) fn lifecycle_callback(
    store: MemorySampleStore,
    role: &'static str,
    metric: LifecycleMetric,
) -> CurrentValueCallback {
    Arc::new(move |observer| {
        store.mark_collected();
        for trigger in [LifecycleTrigger::Startup, LifecycleTrigger::Shutdown] {
            let Some(sample) = store.pending(trigger) else {
                continue;
            };
            let base = || {
                vec![
                    text(RUNTIME),
                    text(role),
                    text(trigger_value(sample.trigger)),
                ]
            };
            let points = match metric {
                LifecycleMetric::Bytes => sample
                    .self_memory
                    .as_ref()
                    .map(|memory| {
                        memory_points(memory, |memory_type| {
                            let mut dimensions = vec![text(memory_type)];
                            dimensions.extend(base());
                            dimensions
                        })
                    })
                    .unwrap_or_default(),
                LifecycleMetric::Sessions => sample
                    .active_sessions
                    .map(|sessions| vec![(CurrentValue::U64(sessions), base())])
                    .unwrap_or_default(),
                LifecycleMetric::Faults => sample
                    .self_memory
                    .as_ref()
                    .and_then(|memory| memory.faults_total)
                    .map(|total| vec![(CurrentValue::U64(total), base())])
                    .unwrap_or_default(),
                LifecycleMetric::Uptime => sample
                    .uptime_seconds
                    .map(|uptime| vec![(CurrentValue::F64(uptime), base())])
                    .unwrap_or_default(),
            };
            submit(observer, points)?;
            if store.mark_lifecycle_exported(trigger, metric)
                && trigger == LifecycleTrigger::Shutdown
            {
                store.notify_shutdown_exported();
            }
        }
        Ok(())
    })
}

/// 经 ITF-I16 登记 7 项 Observable Gauge 的回调，每项指标一份。
pub(crate) struct MetricsRegistrar;

impl MetricsRegistrar {
    /// 登记全部回调；任一登记被拒绝时返回错误，此前成功的登记随句柄丢弃而撤销。
    pub(crate) fn register(
        context: &PluginRunContext,
        store: MemorySampleStore,
        role: &'static str,
    ) -> Result<Vec<Registration>, RegistrationError> {
        use AttributeId::{MemoryType, Role, Runtime, Trigger};
        use MetricId::{
            CodeagentProcessMemoryBytes, CodeagentProcessMemoryLifecycleBytes,
            CodeagentProcessMemoryLifecyclePageFaults, CodeagentProcessMemoryPageFaults,
            CodeagentProcessSessionsActive, CodeagentProcessSessionsLifecycleActive,
            CodeagentProcessUptimeSeconds,
        };
        let entries: [(MetricId, &[AttributeId], CurrentValueCallback); 7] = [
            (
                CodeagentProcessMemoryBytes,
                &[MemoryType, Runtime, Role],
                bytes_callback(store.clone(), role),
            ),
            (
                CodeagentProcessSessionsActive,
                &[Runtime, Role],
                sessions_callback(store.clone(), role),
            ),
            (
                CodeagentProcessMemoryPageFaults,
                &[Runtime, Role],
                faults_callback(store.clone(), role),
            ),
            (
                CodeagentProcessMemoryLifecycleBytes,
                &[MemoryType, Runtime, Role, Trigger],
                lifecycle_callback(store.clone(), role, LifecycleMetric::Bytes),
            ),
            (
                CodeagentProcessSessionsLifecycleActive,
                &[Runtime, Role, Trigger],
                lifecycle_callback(store.clone(), role, LifecycleMetric::Sessions),
            ),
            (
                CodeagentProcessMemoryLifecyclePageFaults,
                &[Runtime, Role, Trigger],
                lifecycle_callback(store.clone(), role, LifecycleMetric::Faults),
            ),
            (
                CodeagentProcessUptimeSeconds,
                &[Runtime, Role, Trigger],
                lifecycle_callback(store.clone(), role, LifecycleMetric::Uptime),
            ),
        ];
        let mut registrations = Vec::new();
        registrations
            .try_reserve(entries.len())
            .map_err(|_| RegistrationError::Capacity)?;
        for (metric, dimensions, callback) in entries {
            registrations.push(register(context, metric, dimensions, callback)?);
        }
        Ok(registrations)
    }
}

fn register(
    context: &PluginRunContext,
    metric: MetricId,
    dimensions: &[AttributeId],
    callback: CurrentValueCallback,
) -> Result<Registration, RegistrationError> {
    context
        .get::<CurrentValueRegistrationService>()
        .map_err(|_| RegistrationError::Closed)?
        .call(|service, caller| service.register_gauge(caller, metric, dimensions, callback))
        .map_err(|_| RegistrationError::Closed)?
}

#[cfg(test)]
#[path = "../../tests/unit/plugin/metrics/tests.rs"]
mod tests;
