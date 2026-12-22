//! Shared instruments for the host and the V2 loop. The host installs its export meter once.

use opentelemetry::{
    KeyValue,
    metrics::{Counter, Histogram, Meter},
};
use std::{
    sync::{
        Arc, OnceLock,
        atomic::{AtomicBool, Ordering},
    },
    time::Instant,
};

static METRICS: OnceLock<Metrics> = OnceLock::new();

struct Metrics {
    terminal: Counter<u64>,
    model_steps: Histogram<u64>,
    first_token: Histogram<f64>,
    throughput: Histogram<f64>,
}

pub fn install(meter: &Meter) {
    let _ = METRICS.set(Metrics {
        terminal: meter
            .u64_counter("codeagent.turn.terminal")
            .with_unit("{turn}")
            .with_description("Settled Turn outcomes")
            .build(),
        model_steps: meter
            .u64_histogram("codeagent.turn.model_steps")
            .with_unit("{step}")
            .with_description("Submitted model steps per settled Turn")
            .with_boundaries(vec![1.0, 2.0, 4.0, 8.0, 16.0, 32.0, 64.0, 128.0])
            .build(),
        first_token: meter
            .f64_histogram("codeagent.provider.stream.time_to_first_token")
            .with_unit("s")
            .with_description(
                "Time from entering the Provider call until its first visible text fragment",
            )
            .with_boundaries(vec![
                0.005, 0.01, 0.025, 0.05, 0.1, 0.25, 0.5, 1.0, 2.5, 5.0, 10.0, 30.0, 60.0, 120.0,
            ])
            .build(),
        throughput: meter
            .f64_histogram("codeagent.provider.stream.output_tokens_per_second")
            .with_unit("{token}/s")
            .with_description(
                "Verified output tokens divided by the total completed streaming call duration",
            )
            .with_boundaries(vec![
                0.5, 1.0, 2.0, 5.0, 10.0, 20.0, 40.0, 80.0, 160.0, 320.0, 640.0, 1_000.0,
            ])
            .build(),
    });
}

/// The label set stays bounded across both execution engines.
#[derive(Clone, Copy)]
pub enum TurnOutcome {
    Completed,
    Failed,
    Cancelled,
    Stopped,
}

impl TurnOutcome {
    fn attribute(self) -> KeyValue {
        KeyValue::new(
            "outcome",
            match self {
                Self::Completed => "completed",
                Self::Failed => "failed",
                Self::Cancelled => "cancelled",
                Self::Stopped => "stopped",
            },
        )
    }

    pub fn record_terminal(self) {
        if let Some(metrics) = METRICS.get() {
            metrics.terminal.add(1, &[self.attribute()]);
        }
    }

    pub fn record_model_steps(self, count: u32) {
        if count > 0
            && let Some(metrics) = METRICS.get()
        {
            metrics
                .model_steps
                .record(u64::from(count), &[self.attribute()]);
        }
    }
}

/// One logical stream. Only visible text starts a sample and only a settled reply has a rate.
pub struct StreamSample {
    metrics: &'static Metrics,
    started: Instant,
    seen: Arc<AtomicBool>,
}

impl StreamSample {
    pub fn first_token_observer(&self) -> impl Fn() + Send + Sync + 'static {
        let metrics = self.metrics;
        let started = self.started;
        let seen = Arc::clone(&self.seen);
        move || record_first_token(metrics, started, &seen)
    }

    pub fn new() -> Option<Self> {
        Some(Self {
            metrics: METRICS.get()?,
            started: Instant::now(),
            seen: Arc::new(AtomicBool::new(false)),
        })
    }

    pub fn observe_token(&self, text: &str) {
        if !text.is_empty() {
            record_first_token(self.metrics, self.started, &self.seen);
        }
    }

    /// 只有完整回执才有已核算的量。SSE 分片数与 Provider 的 Token 数无直接关系。
    pub fn complete(self, output_tokens: u64) {
        if self.seen.load(Ordering::Relaxed) && output_tokens > 0 {
            let elapsed = self.started.elapsed().as_secs_f64();
            if elapsed > 0.0 {
                self.metrics
                    .throughput
                    .record(output_tokens as f64 / elapsed, &[]);
            }
        }
    }
}

fn record_first_token(metrics: &Metrics, started: Instant, seen: &AtomicBool) {
    if !seen.swap(true, Ordering::Relaxed) {
        metrics
            .first_token
            .record(started.elapsed().as_secs_f64(), &[]);
    }
}
