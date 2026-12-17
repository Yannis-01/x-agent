//! Test helper: an OpenTelemetry metrics provider with a manual reader and a reader for exported points.
//! The provider is only used by tests; production code never depends on the OTel SDK.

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

/// One exported data point: its value and its attributes sorted by key.
#[derive(Debug, PartialEq)]
pub struct ExportedPoint {
    /// The value of the data point.
    pub value: f64,
    /// The attributes sorted by key.
    pub attributes: Vec<(String, String)>,
}

/// Wraps the shared manual reader so that it can be given to the provider and kept by the test.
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

/// A metrics provider with a manual reader; `collect` triggers one collection.
pub struct MeterFixture {
    provider: SdkMeterProvider,
    reader: Arc<ManualReader>,
}

impl MeterFixture {
    /// Creates a provider whose resource only carries a fixed service name.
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

    /// The meter with the scope that bootstrap also uses.
    pub fn meter(&self) -> Meter {
        self.provider.meter("codeagent")
    }

    /// Collects synchronously once and returns the exported data.
    pub fn collect(&self) -> ResourceMetrics {
        let mut metrics = ResourceMetrics::default();
        self.reader.collect(&mut metrics).expect("collect");
        metrics
    }
}

impl Default for MeterFixture {
    fn default() -> Self {
        Self::new()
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

/// The numeric types a data point can carry in these tests.
trait Number: Copy {
    /// Converts the value to the floating-point form used for comparison.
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

/// Reads the unit and every data point of one metric in this collection; empty when the metric is absent.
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
