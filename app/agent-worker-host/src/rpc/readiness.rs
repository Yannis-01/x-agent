//! 面向启动监督器的 Worker 握手与启动探测状态。

use super::*;
use agent_config::ConfigSnapshot;
use futures_util::FutureExt;
use std::{future::pending, panic::AssertUnwindSafe};

pub(super) const MAX_PROBE_TIMEOUT: Duration = Duration::from_secs(10);

/// 监督器在 Ready 后才可注册这个 Worker 的能力。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WorkerReadiness {
    WaitingForHandshake,
    Probing,
    Ready,
    HandshakeTimedOut,
    ProbeFailed,
    ProbeTimedOut,
    Draining,
    Closed,
}

/// 与实际握手、调用白名单及租约上限关联的只读视图。
pub struct WorkerCandidateProfile<'a> {
    pub plugin_id: &'a str,
    pub plugin_version: &'a str,
    pub host_api_range: &'a str,
    pub protocol_version: &'a str,
    pub capability_digest: &'a str,
    pub capabilities: &'a [String],
    pub limits: ResourceLimits,
}

pub(super) struct StartupProbe {
    pub(super) timeout: Duration,
    check: Pin<Box<dyn Future<Output = Result<(), WorkerReadError>> + Send>>,
    require_process_health: bool,
}

impl LocalWorkerHost {
    /// 固定已发布快照的运行参数，并由宿主注入一次只读的启动探测。
    /// 探测在身份验证成功后执行。未通过的候选无法接纳业务调用。
    pub fn with_published_profile(
        config: WorkerRpcConfig,
        worker: impl ReadOnlyWorker,
        report_interruption: impl Fn(InterruptedInvocation) + Send + Sync + 'static,
        snapshot: &ConfigSnapshot,
        p95_baseline: Option<Duration>,
        probe: impl Future<Output = Result<(), WorkerReadError>> + Send + 'static,
    ) -> Result<Self, Status> {
        let runtime = &snapshot.profile.runtime;
        let timeout = Duration::from_secs(runtime.health_probe_deadline_seconds);
        Self::build(
            config,
            worker,
            report_interruption,
            WorkerHealthPolicy::for_profile(snapshot, p95_baseline),
            Some(StartupProbe {
                timeout,
                check: Box::pin(probe),
                require_process_health: false,
            }),
        )
    }

    /// 外部进程必须在认证握手后调用 Health，表明其本地启动检查完成。
    pub fn require_process_health(mut self) -> Self {
        if let Some(probe) = self.startup_probe.as_mut() {
            probe.require_process_health = true;
        }
        self
    }

    /// 监听候选就绪、探测失败以及连接关闭。探测失败原因保留至会话结束。
    pub fn readiness(&self) -> watch::Receiver<WorkerReadiness> {
        self.rpc.0.readiness.subscribe()
    }

    /// 发放观测入口前检查候选的冻结配置。启动 nonce 仅由握手逻辑持有。
    pub fn candidate_profile(&self) -> Option<WorkerCandidateProfile<'_>> {
        if self.startup_probe.is_none() || self.candidate_observer_taken {
            return None;
        }
        let config = &self.rpc.0.config;
        Some(WorkerCandidateProfile {
            plugin_id: &config.plugin_id,
            plugin_version: &config.plugin_version,
            host_api_range: &config.host_api_range,
            protocol_version: &config.protocol_version,
            capability_digest: &config.capability_digest,
            capabilities: &config.capabilities,
            limits: config.limits,
        })
    }

    /// 为启动监督器发放当前 Host 唯一的候选观测入口。
    pub fn take_candidate_observer(&mut self) -> Option<watch::Receiver<WorkerReadiness>> {
        self.candidate_profile()?;
        self.candidate_observer_taken = true;
        Some(self.readiness())
    }
}

impl WorkerRpc {
    /// 只有启动探测失败才结束监督等待，从而通知 RPC 服务关闭。
    pub(super) async fn wait_for_probe_failure(&self, startup: Option<StartupProbe>) {
        if let Some(startup) = startup {
            let mut readiness = self.0.readiness.subscribe();
            if readiness
                .wait_for(|state| *state == WorkerReadiness::Probing)
                .await
                .is_err()
            {
                return;
            }
            let check = async {
                if startup.require_process_health {
                    self.0.process_health.notified().await;
                }
                startup.check.await
            };
            let outcome =
                match tokio::time::timeout(startup.timeout, AssertUnwindSafe(check).catch_unwind())
                    .await
                {
                    Ok(Ok(Ok(()))) => WorkerReadiness::Ready,
                    Ok(_) => WorkerReadiness::ProbeFailed,
                    Err(_) => WorkerReadiness::ProbeTimedOut,
                };
            if let Ok(state) = self.state()
                && state.authorized
                && *self.0.readiness.borrow() == WorkerReadiness::Probing
            {
                // 启动探测完成和主动排空用同一把锁串行化。
                self.0.readiness.send_replace(outcome);
                if outcome != WorkerReadiness::Ready {
                    return;
                }
            }
        }
        pending::<()>().await;
    }

    pub(super) fn record_readiness_disconnect(&self, state: &State) {
        let current = *self.0.readiness.borrow();
        let next = match current {
            WorkerReadiness::HandshakeTimedOut
            | WorkerReadiness::ProbeFailed
            | WorkerReadiness::ProbeTimedOut
            | WorkerReadiness::Closed => return,
            WorkerReadiness::WaitingForHandshake
                if state
                    .handshake_deadline
                    .is_some_and(|deadline| tokio::time::Instant::now() >= deadline) =>
            {
                WorkerReadiness::HandshakeTimedOut
            }
            _ => WorkerReadiness::Closed,
        };
        self.0.readiness.send_replace(next);
    }
}
