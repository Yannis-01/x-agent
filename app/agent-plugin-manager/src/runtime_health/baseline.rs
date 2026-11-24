//! 同一次健康周期内有界采样，成熟后的基线固定至实例结束。

use super::LatencyBaseline;
use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};

const LEARNING_SAMPLES: usize = 20;
const MIN_BASELINE: Duration = Duration::from_millis(1);

pub(super) struct Baseline {
    duration: Option<Duration>,
    learning: Option<VecDeque<(Instant, Duration)>>,
}

impl Baseline {
    pub(super) fn new(policy: LatencyBaseline) -> Self {
        Self {
            duration: match policy {
                LatencyBaseline::Fixed(duration) => Some(duration),
                LatencyBaseline::Learn | LatencyBaseline::Disabled => None,
            },
            learning: (policy == LatencyBaseline::Learn).then(VecDeque::new),
        }
    }

    pub(super) fn duration(&self) -> Option<Duration> {
        self.duration
    }

    pub(super) fn record_success(&mut self, now: Instant, latency: Duration, window: Duration) {
        let Some(samples) = self.learning.as_mut() else {
            return;
        };
        if samples.len() == LEARNING_SAMPLES {
            samples.pop_front();
        }
        samples.push_back((now, latency));
        self.consider_window(now, window);
    }

    pub(super) fn consider_window(&mut self, now: Instant, window: Duration) {
        let Some(samples) = &self.learning else {
            return;
        };
        if samples.len() < LEARNING_SAMPLES
            || samples
                .front()
                .is_some_and(|(time, _)| now.duration_since(*time) >= window)
        {
            return;
        }
        // 恰有 20 次成功时，近秩 P95 是第二慢的样本。
        let mut times: Vec<_> = samples.iter().map(|(_, time)| *time).collect();
        let (_, p95, _) = times.select_nth_unstable(LEARNING_SAMPLES - 2);
        self.duration = Some((*p95).max(MIN_BASELINE));
        self.learning = None;
    }

    pub(super) fn reset_learning(&mut self) {
        if let Some(samples) = self.learning.as_mut() {
            samples.clear();
        }
    }
}
