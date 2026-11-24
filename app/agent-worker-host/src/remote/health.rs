//! 宿主侧原生 Worker 调用熔断。每条已认证连接拥有独立采样与探测状态。

use super::{ReadOnlyRemote, RemoteError, wire};
use crate::WorkerFaultCode;
use crate::rpc::WorkerRpcConfig;
use agent_config::{ConfigSnapshot, PublishedProfile};
use agent_plugin_manager::{
    HealthAdmissionKind, LatencyBaseline, RuntimeHealth, RuntimeHealthAdmission,
    RuntimeHealthPolicy, RuntimeHealthReport,
};
use std::{
    future::pending,
    sync::{
        Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};
use tokio::{
    sync::Notify,
    time::{Instant, sleep, timeout},
};
use tonic::Request;

static MANUAL_PROBE_SEQUENCE: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WorkerProbeState {
    Healthy,
    Degraded,
    Unavailable,
}

#[derive(Clone, Copy)]
pub struct RemoteHealthConfig {
    pub policy: RuntimeHealthPolicy,
    pub probe_timeout: Duration,
}

impl RemoteHealthConfig {
    /// 从启动器已发布的配置固定本实例策略。未提供基线时仅用成功业务调用学习。
    pub fn from_published_profile(profile: &ConfigSnapshot, baseline: Option<Duration>) -> Self {
        let runtime = &profile.profile.runtime;
        let health = &runtime.plugin_health;
        Self {
            policy: RuntimeHealthPolicy {
                window: Duration::from_secs(health.window_seconds),
                error_rate_percent: health.error_rate_percent,
                p95_baseline_multiplier: health.p95_baseline_multiplier,
                cooldown: Duration::from_secs(health.cooldown_seconds),
                latency_baseline: baseline.map_or(LatencyBaseline::Learn, LatencyBaseline::Fixed),
            },
            probe_timeout: Duration::from_secs(runtime.health_probe_deadline_seconds),
        }
    }
}

pub(super) struct RemoteHealth {
    state: Mutex<RuntimeHealth>,
    changed: Notify,
    probe_timeout: Duration,
    protocol_version: String,
    capabilities: Vec<String>,
}

impl RemoteHealth {
    pub(super) fn new(
        config: RemoteHealthConfig,
        identity: &WorkerRpcConfig,
    ) -> Result<Self, RemoteError> {
        if config.probe_timeout.is_zero() || config.probe_timeout > Duration::from_secs(10) {
            return Err(RemoteError::ResourceExhausted);
        }
        let state =
            RuntimeHealth::new(config.policy).map_err(|_| RemoteError::ResourceExhausted)?;
        Ok(Self {
            state: Mutex::new(state),
            changed: Notify::new(),
            probe_timeout: config.probe_timeout,
            protocol_version: identity.protocol_version.clone(),
            capabilities: identity.capabilities.clone(),
        })
    }

    pub(super) fn admit_call(&self) -> Result<Sample<'_>, RemoteError> {
        self.admit(HealthAdmissionKind::Regular)
            .ok_or(RemoteError::Unavailable)
    }

    fn admit(&self, kind: HealthAdmissionKind) -> Option<Sample<'_>> {
        let mut state = self.state.lock().ok()?;
        let now = Instant::now().into_std();
        if state.admission_kind(now) != Some(kind) {
            return None;
        }
        let admission = state.admit(now)?;
        Some(Sample {
            health: self,
            admission: Some(admission),
        })
    }
}

pub(super) struct Sample<'a> {
    health: &'a RemoteHealth,
    admission: Option<RuntimeHealthAdmission>,
}

impl Sample<'_> {
    pub(super) fn record(mut self, failed: bool) {
        if let Some(admission) = self.admission.take()
            && let Ok(mut state) = self.health.state.lock()
        {
            state.record(admission, Instant::now().into_std(), failed);
            self.health.changed.notify_one();
        }
    }

    fn complete_probe(mut self, failed: bool) {
        if let Some(admission) = self.admission.take()
            && let Ok(mut state) = self.health.state.lock()
        {
            state.complete_probe(admission, Instant::now().into_std(), failed);
        }
    }
}

impl Drop for Sample<'_> {
    fn drop(&mut self) {
        if let Some(admission) = self.admission.take()
            && let Ok(mut state) = self.health.state.lock()
        {
            // 调用方取消、撤回 Future 或被拒绝时，退还租约而不写入业务样本。
            state.cancel(admission);
        }
    }
}

impl ReadOnlyRemote {
    /// 使用宿主保留的调用租约。独立 Health RPC 不占用业务租约。
    pub fn active_calls(&self) -> Option<u32> {
        let state = &self.state;
        let held = state
            .capacity
            .saturating_sub(state.permits.available_permits());
        (!state.permits.is_closed()).then(|| u32::try_from(held).unwrap_or(u32::MAX))
    }

    /// 仅更新健康阈值，已准入调用与探测的时限保持原样。
    pub async fn follow_health_profile(
        &self,
        profile: Option<PublishedProfile>,
        baseline: Option<Duration>,
    ) {
        crate::health_profile::follow(profile, |snapshot| {
            if let Some(health) = &self.state.health
                && let Ok(mut runtime) = health.state.lock()
            {
                let config = RemoteHealthConfig::from_published_profile(snapshot, baseline);
                if runtime
                    .reconfigure(config.policy, Instant::now().into_std())
                    .is_ok()
                {
                    // 已开始的探测自己的 Future 不变；唤醒尚在等待冷却的监督器。
                    health.changed.notify_one();
                }
            }
        })
        .await;
    }

    pub fn health_report(&self) -> Option<RuntimeHealthReport> {
        Some(
            self.state
                .health
                .as_ref()?
                .state
                .lock()
                .ok()?
                .report(Instant::now().into_std()),
        )
    }

    /// 用同一认证 IPC 执行独立 Health RPC。结果只用于当前请求，不改变熔断器。
    pub async fn manual_health_probe(
        &self,
        budget: Duration,
    ) -> Result<WorkerProbeState, RemoteError> {
        if self.state.permits.is_closed() {
            return Err(RemoteError::Unavailable);
        }
        let budget = self
            .state
            .health
            .as_ref()
            .map_or(budget, |health| budget.min(health.probe_timeout))
            .min(Duration::from_secs(10));
        if budget.is_zero() {
            return Err(RemoteError::Timeout);
        }
        let sequence = MANUAL_PROBE_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let status = self
            .query_health(
                format!("codeagent-host-manual-probe-{sequence}"),
                budget,
                &self.protocol_version,
                &self.capabilities,
            )
            .await?;
        if self.state.permits.is_closed() {
            return Err(RemoteError::Unavailable);
        }
        Ok(match status.as_str() {
            "healthy" => WorkerProbeState::Healthy,
            "degraded" => WorkerProbeState::Degraded,
            _ => WorkerProbeState::Unavailable,
        })
    }

    /// 由连接监督器驱动，探测使用独立 Health RPC，业务请求始终不能充当半开探测。
    pub async fn supervise_health(&self) {
        let Some(health) = &self.state.health else {
            return pending().await;
        };
        let mut sequence = 0_u64;
        loop {
            let next = health
                .state
                .lock()
                .ok()
                .and_then(|state| state.next_probe_in(Instant::now().into_std()));
            match next {
                Some(delay) if delay.is_zero() => {
                    if let Some(sample) = health.admit(HealthAdmissionKind::Probe) {
                        let Some(next_sequence) = sequence.checked_add(1) else {
                            self.state.disconnect();
                            return;
                        };
                        sequence = next_sequence;
                        let result = self.probe(health, sequence).await;
                        sample.complete_probe(!matches!(result, Ok(true)));
                        if result == Err(RemoteError::InvalidReply) {
                            self.state.disconnect();
                            return;
                        }
                    }
                }
                Some(delay) => tokio::select! {
                    () = sleep(delay) => {}
                    () = health.changed.notified() => {}
                },
                None => health.changed.notified().await,
            }
        }
    }

    async fn probe(&self, health: &RemoteHealth, sequence: u64) -> Result<bool, RemoteError> {
        let status = self
            .query_health(
                format!("codeagent-host-probe-{sequence}"),
                health.probe_timeout,
                &health.protocol_version,
                &health.capabilities,
            )
            .await?;
        Ok(status == "healthy")
    }

    async fn query_health(
        &self,
        request_id: String,
        budget: Duration,
        protocol: &str,
        capabilities: &[String],
    ) -> Result<String, RemoteError> {
        let mut request = Request::new(wire::HealthRequest {
            request_id: request_id.clone(),
        });
        request.set_timeout(budget);
        let mut client = self.client.clone();
        let reply = timeout(budget, client.health(request))
            .await
            .map_err(|_| RemoteError::Timeout)
            .and_then(|result| result.map_err(super::status_category));
        let report = match reply {
            Ok(reply) => reply.into_inner(),
            Err(error) => {
                self.faults.record(match error {
                    RemoteError::Timeout => WorkerFaultCode::HealthTimeout,
                    RemoteError::InvalidReply => WorkerFaultCode::InvalidReply,
                    _ => WorkerFaultCode::TransportUnavailable,
                });
                return Err(error);
            }
        };
        if report.request_id.as_deref() != Some(request_id.as_str())
            || report.protocol_version != protocol
            || report.capabilities != capabilities
        {
            self.faults.record(WorkerFaultCode::InvalidReply);
            return Err(RemoteError::InvalidReply);
        }
        let fault = match report.status.as_str() {
            "healthy" => None,
            "degraded" => Some(WorkerFaultCode::HealthDegraded),
            "unhealthy" | "starting" | "draining" | "stopped" => {
                Some(WorkerFaultCode::HealthUnavailable)
            }
            _ => Some(WorkerFaultCode::InvalidReply),
        };
        if let Some(fault) = fault {
            self.faults.record(fault);
        }
        // 回执绑定到已核验的连接与本次请求，业务熔断只消费自动探测结果。
        Ok(report.status)
    }
}
