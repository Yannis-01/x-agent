//! 以有界时间桶和延迟直方图汇总调用结果。

use std::{
    collections::{BTreeMap, VecDeque},
    time::{Duration, Instant},
};

const TIME_BUCKETS: u32 = 300;
const MAX_BUCKETS: usize = TIME_BUCKETS as usize + 1;
const MULTIPLIERS: usize = u8::MAX as usize + 1;
const LINEAR_BITS: usize = 5;
const SUBDIVISION_BITS: usize = 3;
const LINEAR_BINS: usize = 1 << LINEAR_BITS;
const BINS_PER_POWER: usize = 1 << SUBDIVISION_BITS;
const LATENCY_BINS: usize = LINEAR_BINS + (u64::BITS as usize - LINEAR_BITS) * BINS_PER_POWER;

#[derive(Default)]
pub(super) struct Counts {
    pub(super) total: u64,
    pub(super) failed: u64,
    pub(super) latency_samples: u64,
}

impl Counts {
    fn record(&mut self, failed: bool, ratio: Option<u8>) {
        self.total += 1;
        self.failed += u64::from(failed);
        self.latency_samples += u64::from(ratio.is_some());
    }

    fn remove(&mut self, other: &Self) {
        self.total -= other.total;
        self.failed -= other.failed;
        self.latency_samples -= other.latency_samples;
    }

    fn add(&mut self, other: &Self) {
        self.total += other.total;
        self.failed += other.failed;
        self.latency_samples += other.latency_samples;
    }
}

struct TimeBucket {
    start: Instant,
    last: Instant,
    latencies: BTreeMap<usize, u64>,
    report: Counts,
    decision: Counts,
    ratios: BTreeMap<u8, u64>,
    epoch: u64,
}

pub(super) struct Window {
    length: Duration,
    retention: Duration,
    width: Duration,
    buckets: VecDeque<TimeBucket>,
    active_start: usize,
    latencies: [u64; LATENCY_BINS],
    report: Counts,
    epoch: u64,
    pub(super) decision: Counts,
    ratios: [u64; MULTIPLIERS],
    slow_samples: u64,
    multiplier: u8,
}

impl Window {
    pub(super) fn new(length: Duration, multiplier: u8) -> Self {
        Self {
            length,
            retention: length,
            width: bucket_width(length),
            buckets: VecDeque::new(),
            active_start: 0,
            latencies: [0; LATENCY_BINS],
            report: Counts::default(),
            epoch: 0,
            decision: Counts::default(),
            ratios: [0; MULTIPLIERS],
            slow_samples: 0,
            multiplier,
        }
    }

    pub(super) fn epoch(&self) -> u64 {
        self.epoch
    }

    pub(super) fn advance_epoch(&mut self) {
        self.epoch += 1;
        self.decision = Counts::default();
        self.ratios.fill(0);
        self.slow_samples = 0;
    }

    pub(super) fn reconfigure(&mut self, length: Duration, multiplier: u8, now: Instant) {
        self.expire(now);
        if length != self.length {
            // 在原有保留跨度内保留已滑出当前短窗口的桶，配置回滚时仍可重算。
            self.length = length;
            self.retention = self.retention.max(length);
            self.width = bucket_width(length);
            self.rebuild(now);
        }
        if multiplier != self.multiplier {
            self.multiplier = multiplier;
            self.slow_samples = self.ratios[usize::from(multiplier)..].iter().sum();
        }
    }

    pub(super) fn exceeds_latency(&self) -> bool {
        self.slow_samples > self.decision.latency_samples / 20
    }

    pub(super) fn record(
        &mut self,
        end: Instant,
        latency: Duration,
        failed: bool,
        ratio: Option<u8>,
        counts_for_decision: bool,
    ) {
        self.expire(end);
        if self.active_start == self.buckets.len()
            || self
                .buckets
                .back()
                .is_none_or(|bucket| end.duration_since(bucket.start) >= self.width)
        {
            self.buckets.push_back(TimeBucket {
                start: end,
                last: end,
                latencies: BTreeMap::new(),
                report: Counts::default(),
                decision: Counts::default(),
                ratios: BTreeMap::new(),
                epoch: self.epoch,
            });
        }
        let bucket = self.buckets.back_mut().expect("时间桶已创建");
        let bin = latency_bin(latency);
        bucket.last = bucket.last.max(end);
        *bucket.latencies.entry(bin).or_default() += 1;
        self.latencies[bin] += 1;
        bucket.report.record(failed, None);
        self.report.record(failed, None);
        if counts_for_decision {
            if bucket.epoch != self.epoch {
                bucket.epoch = self.epoch;
                bucket.decision = Counts::default();
                bucket.ratios.clear();
            }
            bucket.decision.record(failed, ratio);
            self.decision.record(failed, ratio);
            if let Some(ratio) = ratio {
                *bucket.ratios.entry(ratio).or_default() += 1;
                self.ratios[usize::from(ratio)] += 1;
                self.slow_samples += u64::from(ratio >= self.multiplier);
            }
        }
        self.compact();
    }

    pub(super) fn metrics(&mut self, now: Instant) -> (f64, f64) {
        self.expire(now);
        let total = self.report.total;
        if total == 0 {
            return (0.0, 0.0);
        }
        // 从最大的延迟桶向前累计，定位最近秩 P95 所在的桶。
        let mut remaining = total / 20;
        for (bin, &count) in self.latencies.iter().enumerate().rev() {
            if count > remaining {
                return (
                    self.report.failed as f64 / total as f64,
                    upper_millis(bin) as f64,
                );
            }
            remaining -= count;
        }
        unreachable!("延迟直方图没有包含全部调用");
    }

    pub(super) fn samples(&self) -> u64 {
        self.report.total
    }

    fn expire(&mut self, now: Instant) {
        // 整桶按末样本时间过期；桶的粒度在窗口热更新前后保持有界。
        while let Some(bucket) = self.buckets.get(self.active_start)
            && now.duration_since(bucket.last) >= self.length
        {
            self.active_start += 1;
            for (&bin, &count) in &bucket.latencies {
                self.latencies[bin] -= count;
            }
            self.report.remove(&bucket.report);
            if bucket.epoch == self.epoch {
                self.decision.remove(&bucket.decision);
                for (&ratio, &count) in &bucket.ratios {
                    self.ratios[usize::from(ratio)] -= count;
                    if ratio >= self.multiplier {
                        self.slow_samples -= count;
                    }
                }
            }
        }
        while self
            .buckets
            .front()
            .is_some_and(|bucket| now.duration_since(bucket.last) >= self.retention)
        {
            self.buckets.pop_front();
            self.active_start -= 1;
        }
    }

    fn rebuild(&mut self, now: Instant) {
        self.active_start = self
            .buckets
            .iter()
            .take_while(|bucket| now.duration_since(bucket.last) >= self.length)
            .count();
        self.latencies.fill(0);
        self.report = Counts::default();
        self.decision = Counts::default();
        self.ratios.fill(0);
        for bucket in self.buckets.iter().skip(self.active_start) {
            self.report.add(&bucket.report);
            for (&bin, &count) in &bucket.latencies {
                self.latencies[bin] += count;
            }
            if bucket.epoch == self.epoch {
                self.decision.add(&bucket.decision);
                for (&ratio, &count) in &bucket.ratios {
                    self.ratios[usize::from(ratio)] += count;
                }
            }
        }
        self.slow_samples = self.ratios[usize::from(self.multiplier)..].iter().sum();
    }

    fn compact(&mut self) {
        if self.buckets.len() <= MAX_BUCKETS {
            return;
        }
        // 优先压缩历史，保留当前窗口的新采样粒度。选跨度最小的相邻桶，
        // 避免最古老样本随同一个桶反复向前延展。
        let candidates = if self.active_start >= 2 {
            0..self.active_start - 1
        } else {
            self.active_start..self.buckets.len() - 1
        };
        let earlier = candidates
            .min_by_key(|&index| {
                self.buckets[index + 1]
                    .last
                    .duration_since(self.buckets[index].start)
            })
            .expect("报告或历史区间至少有两个桶");
        let previous = self.buckets.remove(earlier).expect("最早时间桶存在");
        let next = &mut self.buckets[earlier];
        next.start = previous.start;
        next.report.add(&previous.report);
        for (bin, count) in previous.latencies {
            *next.latencies.entry(bin).or_default() += count;
        }
        if next.epoch == previous.epoch {
            next.decision.add(&previous.decision);
            for (ratio, count) in previous.ratios {
                *next.ratios.entry(ratio).or_default() += count;
            }
        }
        if earlier < self.active_start {
            self.active_start -= 1;
        }
    }

    #[cfg(test)]
    pub(super) fn bucket_count(&self) -> usize {
        self.buckets.len()
    }
}

fn bucket_width(length: Duration) -> Duration {
    let width = length / TIME_BUCKETS;
    if width * TIME_BUCKETS < length {
        width + Duration::from_nanos(1)
    } else {
        width
    }
}

fn latency_bin(latency: Duration) -> usize {
    let milliseconds = u64::try_from(latency.as_millis()).unwrap_or(u64::MAX);
    if milliseconds < LINEAR_BINS as u64 {
        return milliseconds as usize;
    }
    // 低延迟按毫秒统计，更高延迟在每个 2 的幂区间保留八个等宽桶。
    let order = milliseconds.ilog2() as usize;
    let position = (milliseconds >> (order - SUBDIVISION_BITS)) as usize - BINS_PER_POWER;
    LINEAR_BINS + (order - LINEAR_BITS) * BINS_PER_POWER + position
}

fn upper_millis(bin: usize) -> u64 {
    if bin < LINEAR_BINS {
        return bin as u64;
    }
    let index = bin - LINEAR_BINS;
    let order = index / BINS_PER_POWER + LINEAR_BITS;
    let upper = index % BINS_PER_POWER + BINS_PER_POWER + 1;
    (((upper as u128) << (order - SUBDIVISION_BITS)) - 1) as u64
}
