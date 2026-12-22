//! Process-local, bounded counters. A partial batch is not a known count of lost spans.
use crate::LOG_TARGET;
use std::sync::atomic::{AtomicU64, Ordering};

#[derive(Default)]
pub(crate) struct Counter(AtomicU64);

impl Counter {
    pub fn inc(&self) {
        self.0.fetch_add(1, Ordering::Relaxed);
    }
    pub fn add(&self, n: usize) {
        self.0.fetch_add(n as u64, Ordering::Relaxed);
    }
    fn take(&self) -> u64 {
        self.0.swap(0, Ordering::Relaxed)
    }
    #[cfg(test)]
    pub fn get(&self) -> u64 {
        self.0.load(Ordering::Relaxed)
    }
}

#[derive(Default)]
pub(crate) struct Diagnostics {
    pub filtered_fields: Counter,
    pub input_overflow: Counter,
    pub business_overflow: Counter,
    pub unmatched_run_ends: Counter,
    pub failed_run_ends_without_start: Counter,
    pub unpaired_tools: Counter,
    pub unmatched_events: Counter,
    pub state_limits: Counter,
    pub expired_runs: Counter,
    pub dropped_roots: Counter,
    pub dropped_children: Counter,
    pub failed_batches: Counter,
    pub partial_batches: Counter,
    pub signal_overflow: Counter,
    pub metric_failures: Counter,
    pub log_failures: Counter,
    pub storage_failures: Counter,
    pub evicted_batches: Counter,
    pub recovered_spans: Counter,
}

impl Diagnostics {
    pub fn input_full(&self) {
        self.input_overflow.inc();
    }
    pub fn filtered(&self) {
        self.filtered_fields.inc();
    }

    // Reset only the counters we report. Never log IDs, endpoint or server text.
    pub fn report(&self) {
        let filtered_fields = self.filtered_fields.take();
        let business_overflow = self.business_overflow.take();
        let input_overflow = self.input_overflow.take();
        let unmatched_run_ends = self.unmatched_run_ends.take();
        let failed_run_ends_without_start = self.failed_run_ends_without_start.take();
        let unpaired_tools = self.unpaired_tools.take();
        let unmatched_events = self.unmatched_events.take();
        let state_limits = self.state_limits.take();
        let expired_runs = self.expired_runs.take();
        let dropped_roots = self.dropped_roots.take();
        let dropped_children = self.dropped_children.take();
        let failed_batches = self.failed_batches.take();
        let partial_batches = self.partial_batches.take();
        let signal_overflow = self.signal_overflow.take();
        let metric_failures = self.metric_failures.take();
        let log_failures = self.log_failures.take();
        let storage_failures = self.storage_failures.take();
        let evicted_batches = self.evicted_batches.take();
        let recovered_spans = self.recovered_spans.take();
        if storage_failures | evicted_batches != 0 {
            tracing::warn!(target: LOG_TARGET, storage_failures, evicted_batches, "OTel storage incomplete");
        }
        if recovered_spans != 0 {
            tracing::info!(target: LOG_TARGET, recovered_spans, "OTel recovered unfinished operations");
        }
        if signal_overflow | metric_failures | log_failures != 0 {
            tracing::warn!(target: LOG_TARGET, signal_overflow, metric_failures, log_failures,
                "OTel signal delivery incomplete");
        }
        // A tool may legitimately settle without executing, e.g. denied by policy.
        if unpaired_tools > 0 {
            tracing::info!(target: LOG_TARGET, unpaired_tools, "OTel tool settlements without start");
        }
        if [
            filtered_fields,
            input_overflow,
            business_overflow,
            unmatched_run_ends,
            failed_run_ends_without_start,
            unmatched_events,
            state_limits,
            expired_runs,
            dropped_roots,
            dropped_children,
            failed_batches,
            partial_batches,
        ]
        .iter()
        .any(|&count| count != 0)
        {
            tracing::warn!(target: LOG_TARGET, filtered_fields, input_overflow, business_overflow, unmatched_run_ends,
                failed_run_ends_without_start, unmatched_events, state_limits, expired_runs,
                dropped_roots, dropped_children, failed_batches, partial_batches,
                "OTel telemetry quality counters");
        }
    }
}
