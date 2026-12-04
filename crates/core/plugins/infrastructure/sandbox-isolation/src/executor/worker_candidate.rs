//! 将通过启动探测的 Worker 状态接入同一候选实例的切流决策。

use agent_plugin_package::PluginManifestExt as _;
use core_runtime_services::worker_host::{
    WorkerCandidateProfile, WorkerCandidateSource, WorkerReadiness,
};
use plugin_framework_contracts::plugin_management::{
    CandidateAttempt, LoadPlan, PackageView, PermissionSet, PluginIdentity, PluginManifest,
    PluginRouting, RouteError, RuntimeKind,
};
use std::collections::BTreeSet;
use thiserror::Error;
use tokio::sync::watch;

mod recovery;
pub use recovery::WorkerRecovery;

#[derive(Debug, Error, Eq, PartialEq)]
pub enum WorkerCandidateError {
    #[error("the host requires a startup probe and an unused candidate observer")]
    StartupObserverUnavailable,
    #[error("the registered plugin is not a Worker")]
    WrongRuntime,
    #[error("the Worker host profile differs from the verified Manifest: {0}")]
    ManifestMismatch(&'static str),
    #[error("the read-only Worker bridge cannot grant the Manifest's external permissions")]
    UnsupportedPermissions,
    #[error("the worker candidate is not ready: {0:?}")]
    NotReady(WorkerReadiness),
    #[error("the worker has not disconnected or started draining: {0:?}")]
    StillConnected(WorkerReadiness),
    #[error("worker candidates do not match the load plan")]
    PlanMismatch,
    #[error(transparent)]
    Route(#[from] RouteError),
}

/// 在宿主依赖装配完成后检查真实的 RPC 握手、启动探测与连接状态。
#[must_use]
pub struct WorkerCandidate {
    attempt: CandidateAttempt,
    readiness: watch::Receiver<WorkerReadiness>,
}

impl WorkerCandidate {
    /// 从具体 Host 获取唯一的监督入口，并登记同一插件和版本的启动批次。
    pub fn start(
        router: &mut dyn PluginRouting,
        host: &mut dyn WorkerCandidateSource,
    ) -> Result<Self, WorkerCandidateError> {
        Self::start_checked(router, host, None, None)
    }

    /// 根据已经解析的计划登记候选。依赖方在其提供方报告就绪后登记。
    pub fn start_from_plan(
        router: &mut dyn PluginRouting,
        plan: &LoadPlan,
        host: &mut dyn WorkerCandidateSource,
    ) -> Result<Self, WorkerCandidateError> {
        Self::start_checked(router, host, Some(plan), None)
    }

    /// 从完整验签的插件包登记候选。通过本机 IPC 连接的 Host 由可信启动器装配。
    pub fn start_verified_package(
        router: &mut dyn PluginRouting,
        package: &dyn PackageView,
        host: &mut dyn WorkerCandidateSource,
    ) -> Result<Self, WorkerCandidateError> {
        Self::start_checked(router, host, None, Some(package))
    }

    fn start_checked(
        router: &mut dyn PluginRouting,
        host: &mut dyn WorkerCandidateSource,
        plan: Option<&LoadPlan>,
        package: Option<&dyn PackageView>,
    ) -> Result<Self, WorkerCandidateError> {
        let profile = host
            .candidate_profile()
            .ok_or(WorkerCandidateError::StartupObserverUnavailable)?;
        let plugin_id = profile.plugin_id;
        let version = profile.plugin_version;
        if let Some(package) = package {
            verify_profile(&profile, &package.plugin().manifest)?;
            router.bind_verified_package(package)?;
        } else {
            verify_profile(&profile, router.manifest(plugin_id, version)?)?;
        }
        let attempt = match plan {
            Some(plan) => {
                router.start_candidate_from_plan(plan, &PluginIdentity::new(plugin_id, version))?
            }
            None => router.start_candidate(plugin_id, version)?,
        };
        // 计划验证失败时保留观测入口。成功登记后在同一独占借用内交付该入口。
        let Some(readiness) = host.take_candidate_observer() else {
            router.fail_candidate(&attempt)?;
            return Err(WorkerCandidateError::StartupObserverUnavailable);
        };
        Ok(Self { attempt, readiness })
    }

    /// 等待握手与探测结果。提交路由前由 `promote` 再次读取实时状态。
    pub async fn wait_for_startup(&self) -> WorkerReadiness {
        let mut observer = self.readiness.clone();
        observer
            .wait_for(|state| !starting(*state))
            .await
            .map(|state| *state)
            .unwrap_or(WorkerReadiness::Closed)
    }

    /// 同步读取连接当前就绪状态。已关闭观察通道不能保留最后一次的 Ready。
    pub fn current_readiness(&self) -> WorkerReadiness {
        let observed = self.readiness.borrow();
        self.observed_state(*observed)
    }

    pub fn readiness_observer(&self) -> watch::Receiver<WorkerReadiness> {
        self.readiness.clone()
    }

    /// 服务注册完成后，将当前就绪或失败状态写入候选，供依赖方继续装配。
    pub fn report_readiness(
        &self,
        router: &mut dyn PluginRouting,
    ) -> Result<WorkerReadiness, RouteError> {
        let observed = self.readiness.borrow();
        let state = self.observed_state(*observed);
        self.apply(router, state)?;
        Ok(state)
    }

    /// 服务注册完成后，在同一同步操作中核对 Host 就绪状态与候选身份，并切换路由。
    pub fn promote(&self, router: &mut dyn PluginRouting) -> Result<(), WorkerCandidateError> {
        let _observed = self.require_ready(router)?;
        let plugin = self.attempt.plugin();
        router.promote(&plugin.plugin_id, &plugin.version)?;
        Ok(())
    }

    /// 按计划顺序验证全部 Worker 候选，然后统一切换这些路由。
    pub fn promote_plan(
        router: &mut dyn PluginRouting,
        plan: &LoadPlan,
        candidates: &[&Self],
    ) -> Result<(), WorkerCandidateError> {
        let entries = plan.entries();
        if entries.len() != candidates.len()
            || entries
                .iter()
                .zip(candidates)
                .any(|(entry, candidate)| &entry.plugin != candidate.attempt.plugin())
        {
            return Err(WorkerCandidateError::PlanMismatch);
        }
        let mut observers = Vec::with_capacity(candidates.len());
        for candidate in candidates {
            observers.push(candidate.require_ready(router)?);
        }
        router.promote_plan(plan)?;
        Ok(())
    }

    fn require_ready(
        &self,
        router: &mut dyn PluginRouting,
    ) -> Result<watch::Ref<'_, WorkerReadiness>, WorkerCandidateError> {
        // 只读守卫保留到切流完成，使断连状态发布与路由提升有确定顺序。
        let observed = self.readiness.borrow();
        let state = self.observed_state(*observed);
        self.apply(router, state)?;
        if state != WorkerReadiness::Ready {
            return Err(WorkerCandidateError::NotReady(state));
        }
        Ok(observed)
    }

    fn observed_state(&self, state: WorkerReadiness) -> WorkerReadiness {
        if (starting(state) || state == WorkerReadiness::Ready)
            && self.readiness.has_changed().is_err()
        {
            WorkerReadiness::Closed
        } else {
            state
        }
    }

    fn apply(
        &self,
        router: &mut dyn PluginRouting,
        state: WorkerReadiness,
    ) -> Result<(), RouteError> {
        match state {
            WorkerReadiness::WaitingForHandshake | WorkerReadiness::Probing => Ok(()),
            WorkerReadiness::Ready => router.confirm_candidate_ready(&self.attempt),
            WorkerReadiness::HandshakeTimedOut
            | WorkerReadiness::ProbeFailed
            | WorkerReadiness::ProbeTimedOut
            | WorkerReadiness::Draining
            | WorkerReadiness::Closed => router.fail_candidate(&self.attempt),
        }
    }
}

fn verify_profile(
    host: &WorkerCandidateProfile<'_>,
    manifest: &PluginManifest,
) -> Result<(), WorkerCandidateError> {
    if manifest.runtime_kind != RuntimeKind::Worker {
        return Err(WorkerCandidateError::WrongRuntime);
    }
    // 当前适配器只有可信宿主的只读调用，外部权限需由后续的隔离宿主显式施加。
    if manifest.permissions != PermissionSet::default() {
        return Err(WorkerCandidateError::UnsupportedPermissions);
    }
    let capability_digest = manifest
        .worker_capability_digest()
        .map_err(RouteError::from)?;
    for (field, expected, actual) in [
        ("plugin_id", manifest.plugin_id.as_str(), host.plugin_id),
        (
            "plugin_version",
            manifest.plugin_version.as_str(),
            host.plugin_version,
        ),
        (
            "host_api_range",
            manifest.host_api_range.as_str(),
            host.host_api_range,
        ),
        (
            "protocol_version",
            manifest.protocol_version.as_str(),
            host.protocol_version,
        ),
        (
            "capability_digest",
            capability_digest.as_str(),
            host.capability_digest,
        ),
    ] {
        if expected != actual {
            return Err(WorkerCandidateError::ManifestMismatch(field));
        }
    }
    // 路由器按清单登记服务。宿主白名单与该集合一致，逐次调用的授权仍由宿主策略处理。
    let allowed: BTreeSet<_> = host.capabilities.iter().collect();
    let declared: BTreeSet<_> = manifest
        .capabilities
        .iter()
        .map(|item| &item.name)
        .collect();
    if allowed != declared || allowed.len() != host.capabilities.len() {
        return Err(WorkerCandidateError::ManifestMismatch("capabilities"));
    }
    let resource = &manifest.resources;
    if u32::try_from(host.limits.max_concurrency).map_or(true, |limit| limit > resource.concurrency)
        || host.limits.max_deadline_ms > resource.deadline_seconds.saturating_mul(1000)
        || host.limits.max_fuel > resource.fuel
    {
        return Err(WorkerCandidateError::ManifestMismatch("resources"));
    }
    Ok(())
}

fn starting(state: WorkerReadiness) -> bool {
    matches!(
        state,
        WorkerReadiness::WaitingForHandshake | WorkerReadiness::Probing
    )
}
