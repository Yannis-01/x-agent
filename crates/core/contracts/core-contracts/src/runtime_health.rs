//! 健康窗口的配置、报告及调用回执契约。
use std::time::Duration;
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
