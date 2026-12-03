//! Worker RPC 的健康状态适配。窗口和回路由插件管理器统一维护。

use crate::worker_host::HealthStatus;
use agent_runtime_health::{
    HealthAdmissionKind, LatencyBaseline, RuntimeHealth, RuntimeHealthAdmission,
    RuntimeHealthPolicy, RuntimeHealthState,
};
use configuration_and_feature_flags_contracts::config::ConfigSnapshot;
use configuration_and_feature_flags_contracts::services::ProfileView;
use std::time::{Duration, Instant};
use tonic::Status;

/// 一个插件版本的宿主侧健康策略。延迟基线由启动器提供。
#[derive(Clone, Copy, Debug)]
pub struct WorkerHealthPolicy {
    pub window: Duration,
    pub error_rate_percent: u8,
    pub p95_baseline_multiplier: u8,
    pub cooldown: Duration,
    pub p95_baseline: Option<Duration>,
}

impl Default for WorkerHealthPolicy {
    fn default() -> Self {
        let policy = RuntimeHealthPolicy::default();
        Self {
            window: policy.window,
            error_rate_percent: policy.error_rate_percent,
            p95_baseline_multiplier: policy.p95_baseline_multiplier,
            cooldown: policy.cooldown,
            p95_baseline: None,
        }
    }
}

pub(super) type Admission = RuntimeHealthAdmission;

pub(super) struct WorkerHealth {
    runtime: RuntimeHealth,
    probe_timeout_ms: u64,
}

impl WorkerHealth {
    pub(super) fn new(policy: WorkerHealthPolicy, probe_timeout: Duration) -> Result<Self, Status> {
        let probe_timeout_ms = u64::try_from(probe_timeout.as_millis())
            .ok()
            .filter(|timeout| *timeout != 0 && probe_timeout <= super::readiness::MAX_PROBE_TIMEOUT)
            .ok_or_else(|| Status::invalid_argument("invalid worker health probe deadline"))?;
        let runtime = RuntimeHealth::new(policy.runtime())
            .map_err(|_| Status::invalid_argument("invalid worker health policy"))?;
        Ok(Self {
            runtime,
            probe_timeout_ms,
        })
    }

    /// 旧只读 RPC 以一个普通调用充当探测；它仍使用原探测时限和独占租约。
    pub(super) fn deadline(&self, now: Instant, remaining_ms: u64) -> Result<u64, Status> {
        match self.runtime.admission_kind(now) {
            Some(HealthAdmissionKind::Regular) => Ok(remaining_ms),
            Some(HealthAdmissionKind::Probe) => Ok(remaining_ms.min(self.probe_timeout_ms)),
            None => Err(Status::unavailable("worker health circuit is open")),
        }
    }

    pub(super) fn admit(&mut self, now: Instant) -> Admission {
        // 传输层持有同一把状态锁，且使用同一时间戳先检查 deadline。
        self.runtime
            .admit(now)
            .expect("health capacity already verified")
    }

    pub(super) fn cancel(&mut self, admission: Admission) {
        self.runtime.cancel(admission);
    }

    pub(super) fn record(&mut self, admission: Admission, end: Instant, failed: bool) {
        self.runtime.record(admission, end, failed);
    }

    pub(super) fn report(
        &mut self,
        now: Instant,
        host_status: HealthStatus,
    ) -> (HealthStatus, f64, f64) {
        let report = self.runtime.report(now);
        let status = if matches!(host_status, HealthStatus::Healthy | HealthStatus::Degraded) {
            match report.state {
                RuntimeHealthState::Healthy => host_status,
                RuntimeHealthState::Degraded => HealthStatus::Degraded,
                RuntimeHealthState::Unhealthy => HealthStatus::Unhealthy,
            }
        } else {
            host_status
        };
        (status, report.error_rate, report.p95_latency_ms)
    }
}

impl WorkerHealthPolicy {
    pub(super) fn for_profile(snapshot: &ConfigSnapshot, p95_baseline: Option<Duration>) -> Self {
        let health = &snapshot.profile.runtime.plugin_health;
        Self {
            window: Duration::from_secs(health.window_seconds),
            error_rate_percent: health.error_rate_percent,
            p95_baseline_multiplier: health.p95_baseline_multiplier,
            cooldown: Duration::from_secs(health.cooldown_seconds),
            p95_baseline,
        }
    }

    fn runtime(self) -> RuntimeHealthPolicy {
        RuntimeHealthPolicy {
            window: self.window,
            error_rate_percent: self.error_rate_percent,
            p95_baseline_multiplier: self.p95_baseline_multiplier,
            cooldown: self.cooldown,
            latency_baseline: self
                .p95_baseline
                .map_or(LatencyBaseline::Disabled, LatencyBaseline::Fixed),
        }
    }
}

impl super::LocalWorkerHost {
    /// 监听启动器已持久发布的策略。仅捕获连接句柄，不延长服务自身的生命周期。
    pub fn follow_health_profile(
        &self,
        profile: Option<ProfileView>,
        baseline: Option<Duration>,
    ) -> impl Future<Output = ()> + Send + 'static {
        let rpc = self.rpc.clone();
        async move {
            crate::worker_host::health_profile::follow(profile, |snapshot| {
                if let Ok(mut state) = rpc.state() {
                    let policy = WorkerHealthPolicy::for_profile(snapshot, baseline).runtime();
                    let _ = state.health.runtime.reconfigure(policy, Instant::now());
                }
            })
            .await;
        }
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/worker_host/rpc/health/tests.rs"]
mod tests;
