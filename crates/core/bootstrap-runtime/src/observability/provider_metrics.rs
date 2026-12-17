//! 流式 Provider 指标只保留单调时钟与已核算的输出用量。

use core_contracts::CallContext;
use opentelemetry::metrics::{Histogram, Meter};
use std::{
    sync::{
        Arc, OnceLock,
        atomic::{AtomicBool, Ordering},
    },
    time::Instant,
};

static METRICS: OnceLock<ProviderMetrics> = OnceLock::new();

struct ProviderMetrics {
    first_token: Histogram<f64>,
    throughput: Histogram<f64>,
}

pub(super) fn install(meter: &Meter) {
    let _ = METRICS.set(ProviderMetrics {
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

pub(super) struct StreamSample {
    metrics: &'static ProviderMetrics,
    started: Instant,
    seen: Arc<AtomicBool>,
}

impl StreamSample {
    pub(super) fn start(context: &mut CallContext) -> Option<Self> {
        let sample = Self::new()?;
        let metrics = sample.metrics;
        let started = sample.started;
        let first_observed = sample.seen.clone();
        context.observe_first_token(move || {
            record_first_token(metrics, started, &first_observed);
        });
        Some(sample)
    }

    pub(super) fn new() -> Option<Self> {
        Some(Self {
            metrics: METRICS.get()?,
            started: Instant::now(),
            seen: Arc::new(AtomicBool::new(false)),
        })
    }

    pub(super) fn observe_token(&self, text: &str) {
        if !text.is_empty() {
            record_first_token(self.metrics, self.started, &self.seen);
        }
    }

    /// 只有完整回执才有已核算的量。SSE 分片数与 Provider 的 Token 数无直接关系。
    pub(super) fn complete(self, output_tokens: u64) {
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

fn record_first_token(metrics: &ProviderMetrics, started: Instant, seen: &AtomicBool) {
    if !seen.swap(true, Ordering::Relaxed) {
        metrics
            .first_token
            .record(started.elapsed().as_secs_f64(), &[]);
    }
}
