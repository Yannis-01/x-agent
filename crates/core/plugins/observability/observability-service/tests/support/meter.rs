//! 测试辅助：手动采集的 OTel 指标 Provider 与导出数据点的读取。

use opentelemetry::KeyValue;
use opentelemetry::metrics::{Meter, MeterProvider};
use opentelemetry_sdk::Resource;
use opentelemetry_sdk::error::OTelSdkResult;
use opentelemetry_sdk::metrics::{
    InstrumentKind, ManualReader, Pipeline, SdkMeterProvider, Temporality,
    data::{AggregatedMetrics, Gauge, MetricData, ResourceMetrics, Sum},
    reader::MetricReader,
};
use std::sync::{Arc, Weak};
use std::time::Duration;

/// 一个导出的数据点：数值与按键排序的维度。
#[derive(Debug, PartialEq)]
pub struct ExportedPoint {
    /// 数据点取值。
    pub value: f64,
    /// 维度，按键排序。
    pub attributes: Vec<(String, String)>,
}

/// 共享同一个手动读取器的包装，使读取器既能交给 Provider 又能留在测试手里。
#[derive(Debug)]
struct SharedReader(Arc<ManualReader>);

impl MetricReader for SharedReader {
    fn register_pipeline(&self, pipeline: Weak<Pipeline>) {
        self.0.register_pipeline(pipeline);
    }
    fn collect(&self, rm: &mut ResourceMetrics) -> OTelSdkResult {
        self.0.collect(rm)
    }
    fn force_flush(&self) -> OTelSdkResult {
        self.0.force_flush()
    }
    fn shutdown_with_timeout(&self, timeout: Duration) -> OTelSdkResult {
        self.0.shutdown_with_timeout(timeout)
    }
    fn temporality(&self, kind: InstrumentKind) -> Temporality {
        self.0.temporality(kind)
    }
}

/// 带手动读取器的指标 Provider；`collect` 触发一次采集。
pub struct MeterFixture {
    provider: SdkMeterProvider,
    reader: Arc<ManualReader>,
}

impl MeterFixture {
    /// 新建 Provider；资源只带固定的服务名。
    pub fn new() -> Self {
        let reader = Arc::new(ManualReader::default());
        let resource = Resource::builder_empty()
            .with_service_name("codeagent.test")
            .build();
        Self {
            provider: SdkMeterProvider::builder()
                .with_reader(SharedReader(reader.clone()))
                .with_resource(resource)
                .build(),
            reader,
        }
    }

    /// 作用域为 `codeagent` 的 Meter。
    pub fn meter(&self) -> Meter {
        self.provider.meter("codeagent")
    }

    /// 同步采集一次并返回导出数据。
    pub fn collect(&self) -> ResourceMetrics {
        let mut metrics = ResourceMetrics::default();
        self.reader.collect(&mut metrics).expect("collect");
        metrics
    }
}

impl Drop for MeterFixture {
    fn drop(&mut self) {
        let _ = self.provider.shutdown();
    }
}

fn attributes<'a>(attributes: impl Iterator<Item = &'a KeyValue>) -> Vec<(String, String)> {
    let mut pairs: Vec<(String, String)> = attributes
        .map(|pair| {
            (
                pair.key.as_str().to_owned(),
                pair.value.as_str().into_owned(),
            )
        })
        .collect();
    pairs.sort();
    pairs
}

/// 数据点的数值类型。
trait Number: Copy {
    /// 转为测试比较用的浮点数。
    fn to_f64(self) -> f64;
}

impl Number for u64 {
    fn to_f64(self) -> f64 {
        self as f64
    }
}

impl Number for i64 {
    fn to_f64(self) -> f64 {
        self as f64
    }
}

impl Number for f64 {
    fn to_f64(self) -> f64 {
        self
    }
}

fn gauge<T: Number>(gauge: &Gauge<T>, out: &mut Vec<ExportedPoint>) {
    for point in gauge.data_points() {
        out.push(ExportedPoint {
            value: point.value().to_f64(),
            attributes: attributes(point.attributes()),
        });
    }
}

fn sum<T: Number>(sum: &Sum<T>, out: &mut Vec<ExportedPoint>) {
    for point in sum.data_points() {
        out.push(ExportedPoint {
            value: point.value().to_f64(),
            attributes: attributes(point.attributes()),
        });
    }
}

/// 读取一项指标在本次采集中的单位与全部数据点；指标不存在时返回空。
pub fn points(metrics: &ResourceMetrics, name: &str) -> (String, Vec<ExportedPoint>) {
    metrics
        .scope_metrics()
        .flat_map(|scope| scope.metrics())
        .find(|metric| metric.name() == name)
        .map(|metric| {
            let mut out = Vec::new();
            match metric.data() {
                AggregatedMetrics::U64(MetricData::Gauge(g)) => gauge(g, &mut out),
                AggregatedMetrics::I64(MetricData::Gauge(g)) => gauge(g, &mut out),
                AggregatedMetrics::F64(MetricData::Gauge(g)) => gauge(g, &mut out),
                AggregatedMetrics::U64(MetricData::Sum(s)) => sum(s, &mut out),
                AggregatedMetrics::I64(MetricData::Sum(s)) => sum(s, &mut out),
                AggregatedMetrics::F64(MetricData::Sum(s)) => sum(s, &mut out),
                _ => {}
            }
            (metric.unit().to_owned(), out)
        })
        .unwrap_or_default()
}
