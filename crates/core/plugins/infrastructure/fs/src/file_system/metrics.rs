use fs_contracts::fs::{FsError, FsErrorCode};
use opentelemetry::{
    KeyValue, global,
    metrics::{Counter, Histogram},
};
use std::time::Duration;

pub(crate) struct FsMetrics {
    operations: Counter<u64>,
    latency: Histogram<f64>,
    lock_wait: Histogram<f64>,
    stale: Counter<u64>,
}

impl FsMetrics {
    pub(crate) fn new() -> Self {
        let meter = global::meter("codeagent.fs");
        Self {
            operations: meter.u64_counter("fs.op.count").build(),
            latency: meter.f64_histogram("fs.op.latency").with_unit("ms").build(),
            lock_wait: meter
                .f64_histogram("fs.lock.wait_ms")
                .with_unit("ms")
                .build(),
            stale: meter.u64_counter("fs.stale_version.count").build(),
        }
    }

    pub(crate) fn operation(&self, op: &'static str, elapsed: Duration, error: Option<&FsError>) {
        let outcome = error.map_or("ok", |error| error.code.as_str());
        let attributes = [KeyValue::new("op", op), KeyValue::new("outcome", outcome)];
        self.operations.add(1, &attributes);
        self.latency.record(milliseconds(elapsed), &attributes);
        if error.is_some_and(|error| error.code == FsErrorCode::StaleVersion) {
            self.stale.add(1, &[]);
        }
    }

    pub(crate) fn lock_wait(&self, op: &'static str, elapsed: Duration) {
        self.lock_wait
            .record(milliseconds(elapsed), &[KeyValue::new("op", op)]);
    }
}

fn milliseconds(duration: Duration) -> f64 {
    duration.as_secs_f64() * 1000.0
}
