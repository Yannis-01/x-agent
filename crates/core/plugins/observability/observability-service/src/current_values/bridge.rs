//! OTel 仪表桥接：每个代次每个条目只创建一个 SDK 回调，转发通过校验的数据点，
//! 并导出失败与违规两项自观测计数。
//!
//! OTel SDK 不注销已登记的回调，所以撤销或退役只改登记表；残留的 SDK 回调由核心的代次检查
//! 变成空操作。创建仪表要取 SDK 的 pipeline 锁，而采集在持有该锁期间执行回调，
//! 因此仪表只在登记线程上创建，并由 `gate` 串行化。

use super::{CurrentValuesCore, validate::Point};
use observability_service_contracts::registry::{
    InstrumentKind, MetricDefinition, MetricId, NumberType,
};
use observability_service_contracts::{AttributeValue, CurrentValue, RegistrationError};
use opentelemetry::KeyValue;
use opentelemetry::metrics::{AsyncInstrument, Counter, Meter};
use std::{
    collections::HashSet,
    fmt::Write as _,
    sync::{Arc, Mutex, PoisonError, atomic::AtomicU64},
};

/// 本代次创建的仪表与自观测计数器。
pub(super) struct Bridge {
    gate: Mutex<()>,
    created: Mutex<HashSet<&'static str>>,
    failures: Option<Counter<u64>>,
    violations: Option<Counter<u64>>,
}

impl Bridge {
    /// 提供了导出 Meter 时创建两项自观测计数器，名称与单位取自注册表。
    pub(super) fn new(meter: Option<&Meter>) -> Self {
        let (failures, violations) = match meter {
            Some(meter) => {
                let failure = MetricId::ObsSubscriberError.definition();
                let violation = MetricId::ObsSchemaViolation.definition();
                let failures = meter
                    .u64_counter(failure.name)
                    .with_unit(failure.unit)
                    .with_description(failure.description)
                    .build();
                let violations = meter
                    .u64_counter(violation.name)
                    .with_unit(violation.unit)
                    .with_description(violation.description)
                    .build();
                (Some(failures), Some(violations))
            }
            None => (None, None),
        };
        Self {
            gate: Mutex::new(()),
            created: Mutex::new(HashSet::new()),
            failures,
            violations,
        }
    }

    /// 一次回调失败。
    pub(super) fn count_failure(&self) {
        if let Some(counter) = &self.failures {
            counter.add(1, &[]);
        }
    }

    /// 一次违规：维度取值越界或同一周期内重复的数据点。
    pub(super) fn count_violation(&self) {
        if let Some(counter) = &self.violations {
            counter.add(1, &[]);
        }
    }

    /// 为条目创建 SDK 仪表与回调；本代次已创建过时不重复创建。
    pub(super) fn ensure_instrument(
        &self,
        meter: Option<&Meter>,
        core: &Arc<CurrentValuesCore>,
        metric: &'static MetricDefinition,
    ) -> Result<(), RegistrationError> {
        let Some(meter) = meter else {
            return Ok(());
        };
        let _gate = self.gate.lock().unwrap_or_else(PoisonError::into_inner);
        let mut created = self.created.lock().unwrap_or_else(PoisonError::into_inner);
        if !created.insert(metric.name) {
            return Ok(());
        }
        let mismatch = || RegistrationError::KindMismatch {
            metric: metric.name,
            expected: metric.kind,
            requested: metric.kind,
        };
        match (metric.kind, metric.number) {
            (InstrumentKind::ObservableGauge, NumberType::U64) => {
                let _ = meter
                    .u64_observable_gauge(metric.name)
                    .with_unit(metric.unit)
                    .with_description(metric.description)
                    .with_callback(callback::<u64>(core.clone(), metric))
                    .build();
            }
            (InstrumentKind::ObservableGauge, NumberType::I64) => {
                let _ = meter
                    .i64_observable_gauge(metric.name)
                    .with_unit(metric.unit)
                    .with_description(metric.description)
                    .with_callback(callback::<i64>(core.clone(), metric))
                    .build();
            }
            (InstrumentKind::ObservableGauge, NumberType::F64) => {
                let _ = meter
                    .f64_observable_gauge(metric.name)
                    .with_unit(metric.unit)
                    .with_description(metric.description)
                    .with_callback(callback::<f64>(core.clone(), metric))
                    .build();
            }
            (InstrumentKind::ObservableUpDownCounter, NumberType::I64) => {
                let _ = meter
                    .i64_observable_up_down_counter(metric.name)
                    .with_unit(metric.unit)
                    .with_description(metric.description)
                    .with_callback(callback::<i64>(core.clone(), metric))
                    .build();
            }
            _ => return Err(mismatch()),
        }
        Ok(())
    }
}

/// 数据点的数值类型；通过校验的数据点一定能转成条目登记的类型。
trait PointValue: Copy + Send + Sync + 'static {
    fn from_current(value: CurrentValue) -> Option<Self>;
}

impl PointValue for u64 {
    fn from_current(value: CurrentValue) -> Option<Self> {
        match value {
            CurrentValue::U64(number) => Some(number),
            _ => None,
        }
    }
}

impl PointValue for i64 {
    fn from_current(value: CurrentValue) -> Option<Self> {
        match value {
            CurrentValue::I64(number) => Some(number),
            _ => None,
        }
    }
}

impl PointValue for f64 {
    fn from_current(value: CurrentValue) -> Option<Self> {
        match value {
            CurrentValue::F64(number) => Some(number),
            _ => None,
        }
    }
}

fn callback<T: PointValue>(
    core: Arc<CurrentValuesCore>,
    metric: &'static MetricDefinition,
) -> impl Fn(&dyn AsyncInstrument<T>) + Send + Sync + 'static {
    move |instrument| {
        core.collect(metric, &mut |value, attributes| {
            if let Some(number) = T::from_current(value) {
                instrument.observe(number, attributes);
            }
        });
    }
}

/// 把一项登记在本周期通过校验的数据点交给导出；同一周期内维度相同的数据点只保留第一个。
pub(super) fn forward(
    points: Vec<Point>,
    seen: &mut HashSet<String>,
    sink: &mut dyn FnMut(CurrentValue, &[KeyValue]),
    violations: &AtomicU64,
    bridge: &Bridge,
) {
    for point in points {
        let mut pairs: Vec<(&str, &str)> = Vec::new();
        if pairs.try_reserve(point.dimensions.len()).is_err() {
            violations.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            bridge.count_violation();
            continue;
        }
        for (name, value) in &point.dimensions {
            let AttributeValue::Text(text) = value;
            let text: &str = text;
            pairs.push((*name, text));
        }
        pairs.sort_unstable();
        let width = pairs
            .iter()
            .map(|(name, value)| name.len().saturating_add(value.len()).saturating_add(2))
            .sum::<usize>();
        let mut key = String::new();
        let mut attributes = Vec::new();
        if key.try_reserve(width).is_err() || attributes.try_reserve(pairs.len()).is_err() {
            violations.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            bridge.count_violation();
            continue;
        }
        for (name, value) in &pairs {
            let _ = write!(key, "{name}={value};");
            attributes.push(KeyValue::new((*name).to_owned(), (*value).to_owned()));
        }
        if !seen.insert(key) {
            violations.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            bridge.count_violation();
            continue;
        }
        sink(point.value, &attributes);
    }
}

#[cfg(test)]
#[path = "../../tests/unit/current_values/bridge/tests.rs"]
mod tests;
