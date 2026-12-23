//! 记录主库写事务和后台阈值快照耗时。写事务使用固定结果类别，快照无标签。

use codeagent_plugin_session_management::storage::WriteTransactionOutcome;
use opentelemetry::{
    KeyValue,
    metrics::{Histogram, Meter},
};
use std::{
    sync::{Arc, OnceLock},
    time::Duration,
};

pub(crate) mod write_telemetry;
pub(crate) use write_telemetry::{
    StorageTelemetryPlugin, StorageTelemetryService, WriteTelemetrySink,
};

static WRITE_DURATION: OnceLock<Histogram<f64>> = OnceLock::new();
static SNAPSHOT_DURATION: OnceLock<Histogram<f64>> = OnceLock::new();

pub(super) fn install(meter: &Meter) {
    let _ = WRITE_DURATION.set(
        meter
            .f64_histogram("codeagent.sqlite.write_transaction.duration")
            .with_unit("s")
            .with_description(
                "Primary SQLite write transaction duration, including writer lock contention",
            )
            .with_boundaries(vec![
                0.0001, 0.0005, 0.001, 0.005, 0.01, 0.025, 0.05, 0.1, 0.25, 0.5, 1.0, 2.5, 5.0,
                10.0,
            ])
            .build(),
    );
    let _ = SNAPSHOT_DURATION.set(
        meter
            .f64_histogram("codeagent.sqlite.snapshot.duration")
            .with_unit("s")
            .with_description("Duration of successfully committed background threshold snapshots")
            .with_boundaries(vec![
                0.0005, 0.001, 0.005, 0.01, 0.025, 0.05, 0.1, 0.25, 0.5, 1.0, 2.0, 5.0, 10.0,
            ])
            .build(),
    );
}

pub(crate) fn default_write_telemetry() -> Option<WriteTelemetrySink> {
    let metric = WRITE_DURATION.get()?;
    Some(Arc::new(move |elapsed, outcome| {
        let value = match outcome {
            WriteTransactionOutcome::Ok => "ok",
            WriteTransactionOutcome::Contention => "contention",
            WriteTransactionOutcome::Error => "error",
        };
        metric.record(elapsed.as_secs_f64(), &[KeyValue::new("outcome", value)]);
    }))
}

pub(crate) fn record_snapshot_duration(elapsed: Duration) {
    if let Some(metric) = SNAPSHOT_DURATION.get() {
        metric.record(elapsed.as_secs_f64(), &[]);
    }
}

