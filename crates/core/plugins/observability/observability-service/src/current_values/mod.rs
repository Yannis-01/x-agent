//! ITF-I16 当前值登记的核心：登记准入、调用方 effect 绑定、采集编排与统计。
//!
//! 登记是调用方 Fiber 的 effect，调用方卸载时撤销。采集由导出周期的 SDK 回调触发：
//! 核心取出该条目有效登记的快照，逐个调用使用方的回调，执行回调期间不持有登记表的锁。

mod bridge;
mod table;
mod validate;

use bridge::Bridge;
use cordis_plugin_sdk::{Context, GenerationCancellation};
use observability_service_contracts::registry::{
    AttributeDefinition, InstrumentKind, MetricDefinition,
};
use observability_service_contracts::{
    CurrentValue, CurrentValueCallback, CurrentValueStats, Registration, RegistrationError,
    Revocable,
};
use opentelemetry::metrics::Meter;
use std::{
    cell::Cell,
    collections::HashSet,
    convert::Infallible,
    panic::{AssertUnwindSafe, catch_unwind},
    sync::{
        Arc, RwLock,
        atomic::{AtomicU64, Ordering},
    },
};
use table::{RegistrationInner, Table, read, write};
use validate::PointBuffer;

thread_local! {
    /// 当前线程是否正在执行采集回调；为真时发起的登记被拒绝。
    static COLLECTING: Cell<bool> = const { Cell::new(false) };
}

/// 进入采集范围的守卫；离开时复位标志，回调 panic 时同样复位。
struct Collecting;

impl Collecting {
    fn enter() -> Self {
        COLLECTING.with(|flag| flag.set(true));
        Self
    }
}

impl Drop for Collecting {
    fn drop(&mut self) {
        COLLECTING.with(|flag| flag.set(false));
    }
}

/// 登记上限。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct CurrentValuesLimits {
    /// 同一调用方插件的有效登记上限。
    pub(crate) per_plugin: usize,
    /// 同一代次的有效登记上限。
    pub(crate) total: usize,
    /// 单次回调可提交的数据点上限。
    pub(crate) points_per_callback: usize,
}

impl Default for CurrentValuesLimits {
    fn default() -> Self {
        Self {
            per_plugin: 4096,
            total: 65536,
            points_per_callback: 1024,
        }
    }
}

/// 调用方 Fiber 上承载撤销的 effect 的标签。
const EFFECT_LABEL: &str = "observability.current_values.registration";

/// 一个代次的当前值登记状态。
pub(crate) struct CurrentValuesCore {
    meter: Option<Meter>,
    cancellation: GenerationCancellation,
    limits: CurrentValuesLimits,
    table: Arc<RwLock<Table>>,
    bridge: Bridge,
    rejected: AtomicU64,
    failures: AtomicU64,
    violations: AtomicU64,
}

impl CurrentValuesCore {
    /// 以导出 Meter（OTLP 关闭时为 `None`）、本代次的取消信号与上限构造核心。
    pub(crate) fn new(
        meter: Option<Meter>,
        cancellation: GenerationCancellation,
        limits: CurrentValuesLimits,
    ) -> Self {
        Self {
            bridge: Bridge::new(meter.as_ref()),
            meter,
            cancellation,
            limits,
            table: Arc::new(RwLock::new(Table::default())),
            rejected: AtomicU64::new(0),
            failures: AtomicU64::new(0),
            violations: AtomicU64::new(0),
        }
    }

    /// 按 D1-5 的顺序准入一项登记；任何一步失败都不改变已有登记，失败计入被拒绝数。
    pub(crate) fn register(
        self: &Arc<Self>,
        caller: &Context,
        metric: &'static MetricDefinition,
        requested: InstrumentKind,
        dimensions: &[&'static AttributeDefinition],
        callback: CurrentValueCallback,
    ) -> Result<Registration, RegistrationError> {
        let result = self.admit(caller, metric, requested, dimensions, callback);
        if result.is_err() {
            self.rejected.fetch_add(1, Ordering::Relaxed);
        }
        result
    }

    fn admit(
        self: &Arc<Self>,
        caller: &Context,
        metric: &'static MetricDefinition,
        requested: InstrumentKind,
        dimensions: &[&'static AttributeDefinition],
        callback: CurrentValueCallback,
    ) -> Result<Registration, RegistrationError> {
        if COLLECTING.with(Cell::get) {
            return Err(RegistrationError::Reentrant);
        }
        if self.cancellation.is_cancelled() {
            return Err(RegistrationError::Closed);
        }
        let fiber = caller.fiber().ok_or(RegistrationError::CallerUnavailable)?;
        let owner = fiber.plugin_identity();
        if metric.kind != requested || metric.kind == InstrumentKind::Counter {
            return Err(RegistrationError::KindMismatch {
                metric: metric.name,
                expected: metric.kind,
                requested,
            });
        }
        if let Some(dimension) = dimensions
            .iter()
            .find(|dimension| !metric.dimensions.iter().any(|d| d.name == dimension.name))
        {
            return Err(RegistrationError::UnknownDimension {
                metric: metric.name,
                attribute: dimension.name,
            });
        }
        let mut declared = Vec::new();
        declared
            .try_reserve(dimensions.len())
            .map_err(|_| RegistrationError::Capacity)?;
        declared.extend_from_slice(dimensions);
        let slot = write(&self.table).admit(owner, self.limits)?;
        if let Err(error) = self
            .bridge
            .ensure_instrument(self.meter.as_ref(), self, metric)
        {
            write(&self.table).release(slot);
            return Err(error);
        }
        let inner = Arc::new(RegistrationInner::new(
            metric,
            declared,
            callback,
            owner,
            self.cancellation.clone(),
            Arc::downgrade(&self.table),
        ));
        if !write(&self.table).insert(slot, inner.clone()) {
            return Err(RegistrationError::Capacity);
        }
        // 撤销登记是调用方 Fiber 的 effect：调用方卸载时由框架执行这段清理。
        let cleanup = inner.clone();
        let bound = fiber
            .effect_scope()
            .defer(EFFECT_LABEL, move || async move {
                cleanup.revoke();
                Ok::<(), Infallible>(())
            });
        if bound.is_err() {
            inner.revoke();
            return Err(RegistrationError::CallerClosing);
        }
        Ok(Registration::new(inner))
    }

    /// 一次采集：对该条目的每项有效登记调用一次回调，把通过校验的数据点交给 `sink`。
    pub(super) fn collect(
        &self,
        metric: &'static MetricDefinition,
        sink: &mut dyn FnMut(CurrentValue, &[opentelemetry::KeyValue]),
    ) {
        if self.cancellation.is_cancelled() {
            return;
        }
        let registrations = read(&self.table).snapshot(metric.name);
        let _collecting = Collecting::enter();
        let mut seen = HashSet::new();
        for registration in registrations {
            let Some(mut buffer) = PointBuffer::new(
                registration.metric,
                &registration.dimensions,
                registration.revoked(),
                self.limits.points_per_callback,
                &self.violations,
            ) else {
                self.failures.fetch_add(1, Ordering::Relaxed);
                self.bridge.count_failure();
                continue;
            };
            let outcome = catch_unwind(AssertUnwindSafe(|| (registration.callback)(&mut buffer)));
            let folded = buffer.folded();
            match outcome {
                Ok(Ok(())) => bridge::forward(
                    buffer.into_points(),
                    &mut seen,
                    sink,
                    &self.violations,
                    &self.bridge,
                ),
                _ => {
                    self.failures.fetch_add(1, Ordering::Relaxed);
                    self.bridge.count_failure();
                }
            }
            // 归入保留值的维度值是既成的违规，不因回调随后的结果而消失。
            for _ in 0..folded {
                self.bridge.count_violation();
            }
        }
    }

    /// 读取统计。
    pub(crate) fn stats(&self) -> CurrentValueStats {
        CurrentValueStats {
            live_registrations: read(&self.table).live(),
            rejected_registrations: self.rejected.load(Ordering::Relaxed),
            callback_failures: self.failures.load(Ordering::Relaxed),
            schema_violations: self.violations.load(Ordering::Relaxed),
        }
    }
}

#[cfg(test)]
#[path = "../../tests/unit/current_values/tests.rs"]
pub(super) mod tests;
