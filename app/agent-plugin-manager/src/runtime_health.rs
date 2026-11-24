//! 每个插件版本实例使用的健康窗口和熔断器。时钟与主动探测由宿主提供。

use std::time::{Duration, Instant};
use thiserror::Error;

mod baseline;
mod window;

const RECOVERY_SUCCESSES: u8 = 3;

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

enum Circuit {
    Closed,
    CoolingDown(Instant),
    Recovering { successes: u8, active: bool },
}

pub struct RuntimeHealth {
    policy: RuntimeHealthPolicy,
    baseline: baseline::Baseline,
    window: window::Window,
    circuit: Circuit,
}

impl RuntimeHealth {
    pub fn new(policy: RuntimeHealthPolicy) -> Result<Self, InvalidRuntimeHealthPolicy> {
        policy.validate()?;
        Ok(Self {
            policy,
            baseline: baseline::Baseline::new(policy.latency_baseline),
            window: window::Window::new(policy.window, policy.p95_baseline_multiplier),
            circuit: Circuit::Closed,
        })
    }

    /// 原地应用窗口和阈值。已启动的调用与探测不被取消或重新发放租约。
    pub fn reconfigure(
        &mut self,
        policy: RuntimeHealthPolicy,
        now: Instant,
    ) -> Result<(), InvalidRuntimeHealthPolicy> {
        policy.validate()?;
        if self.policy == policy {
            return Ok(());
        }
        // 延迟基线属于实例启动身份。热更新只能调整相对于现有基线的倍数。
        if self.policy.latency_baseline != policy.latency_baseline {
            return Err(InvalidRuntimeHealthPolicy);
        }
        self.window
            .reconfigure(policy.window, policy.p95_baseline_multiplier, now);
        self.policy = policy;
        if matches!(self.circuit, Circuit::Closed) && self.exceeds_threshold() {
            self.transition(Circuit::CoolingDown(now));
        } else {
            self.baseline.consider_window(now, policy.window);
        }
        Ok(())
    }

    /// 普通调用与主动探测可以分别等待；该查询不会占用探测租约。
    pub fn admission_kind(&self, now: Instant) -> Option<HealthAdmissionKind> {
        if matches!(self.circuit, Circuit::Closed) {
            Some(HealthAdmissionKind::Regular)
        } else {
            self.next_probe_in(now)
                .filter(Duration::is_zero)
                .map(|_| HealthAdmissionKind::Probe)
        }
    }

    pub fn next_probe_in(&self, now: Instant) -> Option<Duration> {
        match self.circuit {
            Circuit::CoolingDown(start) => Some(
                self.policy
                    .cooldown
                    .saturating_sub(now.duration_since(start)),
            ),
            Circuit::Recovering { active: false, .. } => Some(Duration::ZERO),
            Circuit::Closed | Circuit::Recovering { active: true, .. } => None,
        }
    }

    pub fn admit(&mut self, now: Instant) -> Option<RuntimeHealthAdmission> {
        let kind = self.admission_kind(now)?;
        match &mut self.circuit {
            Circuit::Closed => {}
            Circuit::CoolingDown(_) => {
                self.circuit = Circuit::Recovering {
                    successes: 0,
                    active: true,
                };
            }
            Circuit::Recovering { active, .. } => *active = true,
        }
        Some(RuntimeHealthAdmission {
            epoch: self.window.epoch(),
            start: now,
            kind,
            latency_baseline: self.baseline.duration(),
            probe_multiplier: self.policy.p95_baseline_multiplier,
        })
    }

    pub fn cancel(&mut self, admission: RuntimeHealthAdmission) {
        // 调用者取消不计入错误窗口，并允许再次尝试主动探测。
        if admission.kind == HealthAdmissionKind::Probe
            && admission.epoch == self.window.epoch()
            && let Circuit::Recovering { active, .. } = &mut self.circuit
        {
            *active = false;
        }
    }

    pub fn record(&mut self, admission: RuntimeHealthAdmission, end: Instant, failed: bool) {
        let latency = end.duration_since(admission.start);
        let ratio = admission.latency_baseline.map(|baseline| {
            // 保存最小有界整数信息，之后可以对任何倍数精确重判。
            let exceeded = latency.as_nanos().saturating_sub(1) / baseline.as_nanos();
            u8::try_from(exceeded).unwrap_or(u8::MAX)
        });
        let current_epoch = admission.epoch == self.window.epoch();
        let healthy_round = current_epoch && matches!(self.circuit, Circuit::Closed);
        self.window
            .record(end, latency, failed, ratio, healthy_round);
        if !current_epoch {
            return;
        }
        if admission.kind == HealthAdmissionKind::Probe {
            self.finish_probe(
                end,
                failed || ratio.is_some_and(|ratio| ratio >= admission.probe_multiplier),
            );
            return;
        }
        if self.exceeds_threshold() {
            self.transition(Circuit::CoolingDown(end));
        } else if !failed {
            self.baseline
                .record_success(end, latency, self.policy.window);
        }
    }

    fn exceeds_threshold(&self) -> bool {
        let counts = &self.window.decision;
        u128::from(counts.failed) * 100
            > u128::from(counts.total) * u128::from(self.policy.error_rate_percent)
            || self.window.exceeds_latency()
    }

    /// 主动健康 RPC 的结果只改变回路，避免其时延污染业务调用窗口。
    pub fn complete_probe(
        &mut self,
        admission: RuntimeHealthAdmission,
        end: Instant,
        failed: bool,
    ) {
        if admission.kind == HealthAdmissionKind::Probe && admission.epoch == self.window.epoch() {
            self.finish_probe(end, failed);
        }
    }

    pub fn report(&mut self, now: Instant) -> RuntimeHealthReport {
        let (state, breaker) = match self.circuit {
            Circuit::Closed => (RuntimeHealthState::Healthy, RuntimeBreakerState::Closed),
            Circuit::CoolingDown(_) => (RuntimeHealthState::Unhealthy, RuntimeBreakerState::Open),
            Circuit::Recovering { successes: 0, .. } => {
                (RuntimeHealthState::Unhealthy, RuntimeBreakerState::HalfOpen)
            }
            Circuit::Recovering { .. } => {
                (RuntimeHealthState::Degraded, RuntimeBreakerState::HalfOpen)
            }
        };
        let (error_rate, p95_latency_ms) = self.window.metrics(now);
        RuntimeHealthReport {
            state,
            breaker,
            window: self.policy.window,
            samples: self.window.samples(),
            error_rate,
            p95_latency_ms,
            baseline: self.baseline.duration(),
        }
    }

    fn finish_probe(&mut self, end: Instant, failed: bool) {
        if let Circuit::Recovering { successes, active } = &mut self.circuit {
            if failed {
                self.transition(Circuit::CoolingDown(end));
            } else {
                *successes += 1;
                *active = false;
                if *successes == RECOVERY_SUCCESSES {
                    self.transition(Circuit::Closed);
                }
            }
        }
    }

    fn transition(&mut self, circuit: Circuit) {
        self.circuit = circuit;
        self.window.advance_epoch();
        self.baseline.reset_learning();
    }
}

impl RuntimeHealthPolicy {
    fn validate(self) -> Result<(), InvalidRuntimeHealthPolicy> {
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

#[cfg(test)]
#[path = "../tests/unit/runtime_health/tests.rs"]
mod tests;
