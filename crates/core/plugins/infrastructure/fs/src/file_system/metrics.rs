use core_contracts::fs::{FsError, FsErrorCode};
use opentelemetry::{
    KeyValue, global,
    metrics::{Counter, Histogram, UpDownCounter},
};
use std::time::Duration;

pub(crate) struct FsMetrics {
    operations: Counter<u64>,
    latency: Histogram<f64>,
    lock_wait: Histogram<f64>,
    stale: Counter<u64>,
    not_observed: Counter<u64>,
    denied: Counter<u64>,
    read_state_entries: UpDownCounter<i64>,
    read_state_evicted: Counter<u64>,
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
            not_observed: meter.u64_counter("fs.not_observed.count").build(),
            denied: meter.u64_counter("fs.access_denied.count").build(),
            read_state_entries: meter.i64_up_down_counter("fs.read_state.entries").build(),
            read_state_evicted: meter.u64_counter("fs.read_state.evicted.count").build(),
        }
    }

    pub(crate) fn operation(
        &self,
        op: &'static str,
        backend: &'static str,
        elapsed: Duration,
        error: Option<&FsError>,
    ) {
        let outcome = error.map_or("ok", |error| error.code.as_str());
        let attributes = [
            KeyValue::new("op", op),
            KeyValue::new("backend", backend),
            KeyValue::new("outcome", outcome),
        ];
        self.operations.add(1, &attributes);
        self.latency.record(milliseconds(elapsed), &attributes);
        if let Some(error) = error {
            match error.code {
                FsErrorCode::StaleVersion => self.stale.add(1, &[]),
                FsErrorCode::NotObserved => self.not_observed.add(1, &[]),
                FsErrorCode::AccessDenied => self.denied.add(
                    1,
                    &[KeyValue::new(
                        "mode",
                        error.access_mode.map_or("unknown", |mode| mode.as_str()),
                    )],
                ),
                _ => {}
            }
        }
    }

    pub(crate) fn lock_wait(&self, op: &'static str, elapsed: Duration) {
        self.lock_wait
            .record(milliseconds(elapsed), &[KeyValue::new("op", op)]);
    }

    /// Records the change in live read-before-write entries across the store.
    pub(crate) fn read_state_entries(&self, delta: i64) {
        if delta != 0 {
            self.read_state_entries.add(delta, &[]);
        }
    }

    pub(crate) fn read_state_evicted(&self, count: u64) {
        if count != 0 {
            self.read_state_evicted.add(count, &[]);
        }
    }
}

fn milliseconds(duration: Duration) -> f64 {
    duration.as_secs_f64() * 1000.0
}
