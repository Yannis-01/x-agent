//! 托管工具只导出固定结果类别、调用次数与耗时。

use super::component::tool_outcome;
use agent_contracts::ErrorCategory;
use agent_kernel::TextToolOutcome;
use opentelemetry::{
    KeyValue,
    metrics::{Counter, Histogram, Meter},
};
use std::{
    sync::{Arc, OnceLock},
    time::{Duration, Instant},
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

pub(crate) async fn observe(
    selection: Option<&ToolTelemetryService>,
    operation: impl Future<Output = Result<TextToolOutcome, ErrorCategory>>,
) -> Result<TextToolOutcome, ErrorCategory> {
    // 有应用选择时，停用或过期的代次丢弃样本。单体测试和旧嵌入入口保留默认出口。
    let default = selection.is_none().then(|| METRICS.get()).flatten();
    if !selection.is_some_and(ToolTelemetryService::accepts_samples) && default.is_none() {
        return operation.await;
    }
    let started = Instant::now();
    let result = operation.await;
    // 未知副作用、拒绝和审批来自类型化结果，过程不读取工具或业务标识。
    let outcome = tool_outcome(&result);
    if let Some(selection) = selection {
        selection.record(started.elapsed(), outcome);
    } else if let Some(default) = default {
        default.record(started.elapsed(), outcome);
    }
    result
}

pub(crate) fn default_tool_telemetry() -> Option<ToolTelemetrySink> {
    let metrics = METRICS.get()?;
    Some(Arc::new(move |elapsed, outcome| {
        metrics.record(elapsed, outcome)
    }))
}
