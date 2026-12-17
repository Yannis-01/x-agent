//! 托管工具只导出固定结果类别、调用次数与耗时。

use opentelemetry::{
    KeyValue,
    metrics::{Counter, Histogram, Meter},
};
use std::{
    sync::{Arc, OnceLock},
    time::Duration,
};

mod telemetry;
pub(crate) use telemetry::{ToolTelemetryPlugin, ToolTelemetryService, ToolTelemetrySink};

static METRICS: OnceLock<ToolMetrics> = OnceLock::new();

struct ToolMetrics {
    calls: Counter<u64>,
    duration: Histogram<f64>,
}

impl ToolMetrics {
    fn record(&self, elapsed: Duration, outcome: &'static str) {
        let attributes = [KeyValue::new("outcome", outcome)];
        self.calls.add(1, &attributes);
        self.duration.record(elapsed.as_secs_f64(), &attributes);
    }
}

pub(super) fn install(meter: &Meter) {
    let _ = METRICS.set(ToolMetrics {
        calls: meter
            .u64_counter("codeagent.tool.calls")
            .with_unit("{call}")
            .with_description("Hosted tool call outcomes")
            .build(),
        duration: meter
            .f64_histogram("codeagent.tool.duration")
            .with_unit("s")
            .with_description("Duration of hosted tool calls")
            .build(),
    });
}

pub(crate) fn default_tool_telemetry() -> Option<ToolTelemetrySink> {
    let metrics = METRICS.get()?;
    Some(Arc::new(move |elapsed, outcome| {
        metrics.record(elapsed, outcome)
    }))
}

pub(crate) fn standalone_service() -> Option<Arc<ToolTelemetryService>> {
    struct DefaultTelemetry(ToolTelemetrySink);
    impl observability_service_contracts::services::ToolTelemetryBackend for DefaultTelemetry {
        fn accepts_samples(&self) -> bool {
            true
        }
        fn record(&self, elapsed: Duration, outcome: &'static str) {
            (self.0)(elapsed, outcome);
        }
    }
    default_tool_telemetry().map(|sink| Arc::new(ToolTelemetryService::new(DefaultTelemetry(sink))))
}
