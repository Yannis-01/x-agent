//! 仅投影宿主采集的聚合健康状态，选择修订仍由生命周期协调器持有。

use super::manual_health::{CheckSource, CheckStatus};
use codeagent_plugin_extension_management::{
    PluginLoad, PluginPackagePin, RuntimeBreakerState, RuntimeHealthReport, RuntimeHealthState,
};
use codeagent_plugin_sandbox_isolation::executor::{RunningWorker, WorkerProcessObservation};
use core_runtime_services::worker_host::{
    ReadOnlyRemote, WorkerFault, WorkerHostObservation, WorkerReadiness,
};
use serde::Serialize;
use std::time::Duration;
use tokio::sync::watch;

mod dependencies;
mod probe;
pub(super) use dependencies::PluginDependencies;
pub(super) use dependencies::{WorkerDependencyRole, optional_dependency_diagnostic};
pub(super) use probe::WorkerProbeFence;

#[derive(Serialize)]
pub(crate) struct WorkerHealthView {
    managed: bool,
    connection: Connection,
    #[serde(skip_serializing_if = "Option::is_none")]
    window: Option<Window>,
    #[serde(skip_serializing_if = "Option::is_none")]
    resources: Option<WorkerResources>,
    #[serde(skip_serializing_if = "Option::is_none")]
    last_fault: Option<WorkerFault>,
    #[serde(skip_serializing_if = "Option::is_none")]
    dependencies: Option<PluginDependencies>,
}

#[derive(Serialize)]
pub(super) struct WorkerResources {
    #[serde(skip_serializing_if = "Option::is_none")]
    cpu_millis: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    resident_memory_bytes: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    disk_used_bytes: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    active_calls: Option<u32>,
}

#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
enum Connection {
    Ready,
    Unavailable,
    NotSelected,
}

#[derive(Serialize)]
struct Window {
    state: &'static str,
    breaker: &'static str,
    window_seconds: u64,
    samples: u64,
    error_rate_basis_points: u16,
    p95_latency_ms: u64,
    baseline_latency_ms: Option<u64>,
}

impl From<RuntimeHealthReport> for Window {
    fn from(report: RuntimeHealthReport) -> Self {
        Self {
            state: match report.state {
                RuntimeHealthState::Healthy => "healthy",
                RuntimeHealthState::Degraded => "degraded",
                RuntimeHealthState::Unhealthy => "unhealthy",
            },
            breaker: match report.breaker {
                RuntimeBreakerState::Closed => "closed",
                RuntimeBreakerState::Open => "open",
                RuntimeBreakerState::HalfOpen => "half_open",
            },
            window_seconds: report.window.as_secs(),
            samples: report.samples,
            error_rate_basis_points: (report.error_rate * 10_000.0).round() as u16,
            p95_latency_ms: report.p95_latency_ms.round() as u64,
            baseline_latency_ms: report
                .baseline
                .map(|duration| u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)),
        }
    }
}

impl WorkerHealthView {
    pub(super) fn managed(
        selected: bool,
        worker: Option<(&RunningWorker, Option<&PluginLoad>)>,
        unavailable_fault: Option<WorkerFault>,
    ) -> Self {
        if let Some((worker, load)) = worker {
            return WorkerObservation::capture(worker, load).view(true);
        }
        Self {
            managed: true,
            connection: if selected {
                Connection::Unavailable
            } else {
                Connection::NotSelected
            },
            window: None,
            resources: None,
            last_fault: unavailable_fault.filter(|_| selected),
            dependencies: None,
        }
    }
}

/// 固定绑定不参与在线治理。这里只保留已验签身份和同一进程的只读状态句柄。
#[derive(Clone)]
pub(crate) struct FixedWorkerHealth {
    plugin_id: String,
    pin: PluginPackagePin,
    observation: WorkerObservation,
    probe_fence: WorkerProbeFence,
}

impl FixedWorkerHealth {
    pub(super) fn capture(
        plugin_id: String,
        pin: PluginPackagePin,
        worker: &RunningWorker,
        load: Option<&PluginLoad>,
        probe_fence: WorkerProbeFence,
    ) -> Self {
        Self {
            plugin_id,
            pin,
            observation: WorkerObservation::capture(worker, load),
            probe_fence,
        }
    }

    pub(crate) fn observe(&self, plugin_id: &str) -> Option<(&PluginPackagePin, WorkerHealthView)> {
        if plugin_id != self.plugin_id {
            return None;
        }
        Some((&self.pin, self.observation.view(false)))
    }

    pub(super) fn plugin_id(&self) -> &str {
        &self.plugin_id
    }

    pub(super) fn manual_target(&self) -> WorkerProbeTarget {
        WorkerProbeTarget {
            version: Some(self.pin.version.clone()),
            observation: Some(self.observation.clone()),
            probe_fence: Some(self.probe_fence.clone()),
            unavailable_fault: None,
        }
    }
}

/// 在协调锁内捕获身份和进程连接，释放协调锁后执行只读检查。
pub(crate) struct WorkerProbeTarget {
    pub(super) version: Option<String>,
    observation: Option<WorkerObservation>,
    probe_fence: Option<WorkerProbeFence>,
    unavailable_fault: Option<WorkerFault>,
}

impl WorkerProbeTarget {
    pub(super) fn capture(
        version: Option<String>,
        worker: Option<(&RunningWorker, Option<&PluginLoad>, WorkerProbeFence)>,
        unavailable_fault: Option<WorkerFault>,
    ) -> Self {
        let (observation, probe_fence) = worker
            .map(|(worker, load, fence)| {
                (Some(WorkerObservation::capture(worker, load)), Some(fence))
            })
            .unwrap_or_default();
        Self {
            version,
            observation,
            probe_fence,
            unavailable_fault,
        }
    }

    pub(super) async fn check(&self, budget: Duration) -> (CheckSource, CheckStatus) {
        if self.version.is_none() {
            return (CheckSource::Observation, CheckStatus::NotSelected);
        }
        let Some(observation) = self.observation.as_ref().filter(|worker| worker.is_ready()) else {
            return (CheckSource::Observation, CheckStatus::Unavailable);
        };
        let Some(remote) = &observation.remote else {
            // 入站控制 Worker 只具备已认证进程的 Probe 状态，没有对端 Health RPC。
            return (CheckSource::Observation, CheckStatus::Healthy);
        };
        let Some(fence) = &self.probe_fence else {
            return (CheckSource::Observation, CheckStatus::Unavailable);
        };
        let mut readiness = observation.readiness.clone();
        codeagent_plugin_runtime_diagnostics::worker_probe::until_retired(
            async move {
                let _ = readiness
                    .wait_for(|state| *state != WorkerReadiness::Ready)
                    .await;
            },
            fence.run(
                budget,
                || observation.is_ready(),
                |remaining| remote.manual_health_probe(remaining),
            ),
        )
        .await
    }

    pub(super) fn resources(&self) -> Option<WorkerResources> {
        self.version.as_ref()?;
        self.observation.as_ref()?.resources()
    }

    pub(super) fn last_fault(&self) -> Option<WorkerFault> {
        self.version.as_ref()?;
        match &self.observation {
            Some(worker) => worker.last_fault(),
            None => self.unavailable_fault,
        }
    }

    pub(super) fn dependencies(&self) -> Option<PluginDependencies> {
        self.version.as_ref()?;
        let worker = self.observation.as_ref()?;
        worker.dependencies.filter(|_| worker.is_ready())
    }
}

/// 宿主租约、进程句柄和握手状态来自同一经核验的 Worker 实例。
#[derive(Clone)]
struct WorkerObservation {
    readiness: watch::Receiver<WorkerReadiness>,
    remote: Option<ReadOnlyRemote>,
    process: WorkerProcessObservation,
    host: WorkerHostObservation,
    dependencies: Option<PluginDependencies>,
}

impl WorkerObservation {
    fn capture(worker: &RunningWorker, load: Option<&PluginLoad>) -> Self {
        Self {
            readiness: worker.candidate().readiness_observer(),
            remote: worker.remote(),
            process: worker.process_observation(),
            host: worker.host_observation(),
            dependencies: load.map(dependencies::summarize),
        }
    }

    fn view(&self, managed: bool) -> WorkerHealthView {
        // 被动查询不发送 Health RPC，也不消费业务名额。
        let (window, resources) = if self.is_ready() {
            (
                self.remote
                    .as_ref()
                    .and_then(ReadOnlyRemote::health_report)
                    .map(Window::from),
                self.resources(),
            )
        } else {
            (None, None)
        };
        let ready = self.is_ready();
        WorkerHealthView {
            managed,
            connection: if ready {
                Connection::Ready
            } else {
                Connection::Unavailable
            },
            window: window.filter(|_| ready),
            resources: resources.filter(|_| ready),
            last_fault: self.last_fault(),
            dependencies: self.dependencies.filter(|_| ready),
        }
    }

    fn last_fault(&self) -> Option<WorkerFault> {
        self.host.fault_observation().latest()
    }

    fn resources(&self) -> Option<WorkerResources> {
        if !self.is_ready() {
            return None;
        }
        let measured = self.process.sample();
        // 两个方向都配置时，任一端不可读即省略合计，避免上报偏小的计数。
        let active_calls = self.host.active_calls().and_then(|inbound| {
            self.remote.as_ref().map_or(Some(inbound), |remote| {
                remote
                    .active_calls()
                    .and_then(|outbound| inbound.checked_add(outbound))
            })
        });
        let sample = WorkerResources {
            cpu_millis: measured.cpu_millis,
            resident_memory_bytes: measured.resident_memory_bytes,
            disk_used_bytes: measured.disk_used_bytes,
            active_calls,
        };
        (self.is_ready()
            && [
                sample.cpu_millis,
                sample.resident_memory_bytes,
                sample.disk_used_bytes,
                sample.active_calls.map(u64::from),
            ]
            .iter()
            .any(Option::is_some))
        .then_some(sample)
    }

    fn is_ready(&self) -> bool {
        self.readiness.has_changed().is_ok() && *self.readiness.borrow() == WorkerReadiness::Ready
    }
}
