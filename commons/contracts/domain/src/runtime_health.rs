//! 健康窗口的配置、报告及调用回执契约。
use std::time::{Duration, Instant};
use thiserror::Error;
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LatencyBaseline {
    /// 合作方尚未提供可比较的延迟基线，仅按错误率熔断。
    Disabled,
    Fixed(Duration),
    /// 在同一次健康周期且仍处于窗口的 20 个成功样本上计算近秩 P95。
    Learn,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RuntimeHealthPolicy {
    pub window: Duration,
    pub error_rate_percent: u8,
    pub p95_baseline_multiplier: u8,
    pub cooldown: Duration,
    pub latency_baseline: LatencyBaseline,
}

impl Default for RuntimeHealthPolicy {
    fn default() -> Self {
        Self {
            window: Duration::from_secs(300),
            error_rate_percent: 5,
            p95_baseline_multiplier: 2,
            cooldown: Duration::from_secs(60),
            latency_baseline: LatencyBaseline::Learn,
        }
    }
}

#[derive(Debug, Error, Eq, PartialEq)]
#[error("invalid plugin runtime health policy")]
pub struct InvalidRuntimeHealthPolicy;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RuntimeHealthState {
    Healthy,
    Degraded,
    Unhealthy,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RuntimeBreakerState {
    Closed,
    Open,
    HalfOpen,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum HealthAdmissionKind {
    Regular,
    Probe,
}

/// 回执或撤销必须消费相应租约。旧轮次的结束结果不能影响新轮次决策。
pub struct RuntimeHealthAdmission {
    epoch: u64,
    start: Instant,
    kind: HealthAdmissionKind,
    latency_baseline: Option<Duration>,
    probe_multiplier: u8,
}
impl RuntimeHealthAdmission {
    #[doc(hidden)]
    pub fn issued(
        epoch: u64,
        start: Instant,
        kind: HealthAdmissionKind,
        latency_baseline: Option<Duration>,
        probe_multiplier: u8,
    ) -> Self {
        Self {
            epoch,
            start,
            kind,
            latency_baseline,
            probe_multiplier,
        }
    }
    #[doc(hidden)]
    pub fn epoch(&self) -> u64 {
        self.epoch
    }
    #[doc(hidden)]
    pub fn start(&self) -> Instant {
        self.start
    }
    #[doc(hidden)]
    pub fn kind(&self) -> HealthAdmissionKind {
        self.kind
    }
    #[doc(hidden)]
    pub fn latency_baseline(&self) -> Option<Duration> {
        self.latency_baseline
    }
    #[doc(hidden)]
    pub fn probe_multiplier(&self) -> u8 {
        self.probe_multiplier
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RuntimeHealthReport {
    pub state: RuntimeHealthState,
    pub breaker: RuntimeBreakerState,
    pub window: Duration,
    pub samples: u64,
    /// 0 至 1。
    pub error_rate: f64,
    /// 用于报告的近似近秩 P95，熔断判定直接按超限样本计数。
    pub p95_latency_ms: f64,
    /// None 表示未配置基线，或学习样本尚未成熟。
    pub baseline: Option<Duration>,
}

impl RuntimeHealthPolicy {
    pub fn validate(self) -> Result<(), InvalidRuntimeHealthPolicy> {
        if self.window.is_zero()
            || self.cooldown.is_zero()
            || !(1..=100).contains(&self.error_rate_percent)
            || self.p95_baseline_multiplier == 0
            || matches!(self.latency_baseline, LatencyBaseline::Fixed(duration) if duration.is_zero())
        {
            return Err(InvalidRuntimeHealthPolicy);
        }
        Ok(())
    }
}
