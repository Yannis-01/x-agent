//! 固定调用的签名版本及宿主授权，Tool 和 Provider 共用。

use crate::{
    plugin_inventory::PluginDispatchFence,
    service::critical_policy::{PolicyService, validate_worker_call_identity},
};
use codeagent_plugin_agent_runtime::v1::agent_loop::TextProviderIdentity;
use codeagent_plugin_extension_management::{PluginManagerService, PluginRouter};
use core_contracts::{CallContext, ErrorCategory};
use core_runtime_services::worker_host::{
    remote::{ReadOnlyRemote, RemoteError},
    rpc::WorkerReadiness,
};
use std::{
    sync::{Arc, Mutex, Weak},
    time::Duration,
};
use tokio::sync::watch;

#[cfg(test)]
#[path = "../tests/unit/worker_route/tests.rs"]
mod tests;

#[derive(Clone)]
pub(crate) enum WorkerRoutePolicy {
    ReadOnly(Weak<PolicyService>),
    IdentityOnly,
}

impl WorkerRoutePolicy {
    fn validate(
        &self,
        identity: &TextProviderIdentity,
        ctx: &CallContext,
    ) -> Result<(), ErrorCategory> {
        match self {
            Self::ReadOnly(policy) => policy
                .upgrade()
                .ok_or(ErrorCategory::Unavailable)?
                .authorize_verified_read_only_worker(identity, ctx),
            Self::IdentityOnly => validate_worker_call_identity(identity, ctx),
        }
    }
}

#[derive(Clone)]
pub(crate) struct VerifiedWorkerRoute {
    pub(crate) identity: TextProviderIdentity,
    pub(crate) remote: ReadOnlyRemote,
    policy: WorkerRoutePolicy,
    manager: Arc<PluginManagerService>,
    router: Option<Arc<Mutex<PluginRouter>>>,
    readiness: watch::Receiver<WorkerReadiness>,
    lease: Arc<()>,
    fence: PluginDispatchFence,
}

impl VerifiedWorkerRoute {
    pub(crate) fn new(
        identity: TextProviderIdentity,
        remote: ReadOnlyRemote,
        manager: Arc<PluginManagerService>,
        router: Arc<Mutex<PluginRouter>>,
        readiness: watch::Receiver<WorkerReadiness>,
        fence: PluginDispatchFence,
        policy: WorkerRoutePolicy,
    ) -> Self {
        let mut route = Self::pinned(identity, remote, manager, readiness, fence, policy);
        route.router = Some(router);
        route
    }

    /// 协调器只从已发布的实例发放租约。调用验证该实例的实时连接，不重新解析当前版本。
    pub(crate) fn pinned(
        identity: TextProviderIdentity,
        remote: ReadOnlyRemote,
        manager: Arc<PluginManagerService>,
        readiness: watch::Receiver<WorkerReadiness>,
        fence: PluginDispatchFence,
        policy: WorkerRoutePolicy,
    ) -> Self {
        Self {
            identity,
            remote,
            policy,
            manager,
            router: None,
            readiness,
            lease: Arc::new(()),
            fence,
        }
    }

    pub(crate) fn validate(&self, ctx: &CallContext) -> Result<(), ErrorCategory> {
        let plugin = self.identity.plugin_id.as_ref();
        let version = self.identity.plugin_version.as_ref();
        self.policy.validate(&self.identity, ctx)?;
        self.manager
            .select_route(|| {
                let current = self.router.as_ref().is_none_or(|router| {
                    router.lock().is_ok_and(|router| {
                        router
                            .routed_version(plugin)
                            .is_ok_and(|value| value == version)
                    })
                });
                if !current || !self.is_ready() {
                    return Err(ErrorCategory::Unavailable);
                }
                self.fence.check()
            })
            .map_err(|_| ErrorCategory::Unavailable)?
    }

    pub(crate) fn is_ready(&self) -> bool {
        self.readiness.has_changed().is_ok() && *self.readiness.borrow() == WorkerReadiness::Ready
    }

    pub(crate) fn publication_permit(
        &self,
        ctx: &CallContext,
    ) -> Result<std::fs::File, ErrorCategory> {
        self.validate(ctx)?;
        let permit = self.fence.publication_permit()?;
        // 实例可能在等撤销锁时退出。只复查连接信号，避免反向获取路由锁。
        if !self.is_ready() || !self.manager.is_available() {
            return Err(ErrorCategory::Unavailable);
        }
        Ok(permit)
    }

    /// 只读请求和并发撤销共用发布锁，连接检查完成后可并行调用同一 Worker。
    pub(crate) fn try_read_dispatch_permit(
        &self,
        ctx: &CallContext,
    ) -> Result<std::fs::File, ErrorCategory> {
        self.validate(ctx)?;
        let permit = self.fence.try_read_dispatch_permit()?;
        if !self.is_ready() {
            return Err(ErrorCategory::Unavailable);
        }
        self.policy.validate(&self.identity, ctx)?;
        self.manager
            .select_route(|| permit)
            .map_err(|_| ErrorCategory::Unavailable)
    }

    /// 事务提交依据已派发的签名身份，Worker 回复后不再依赖进程就绪状态。
    pub(crate) fn try_state_publication_permit(&self) -> Result<std::fs::File, ErrorCategory> {
        self.fence.try_publication_permit()
    }

    pub(crate) fn has_leases(&self) -> bool {
        Arc::strong_count(&self.lease) > 1
    }
}

pub(crate) async fn cancelled(context: &CallContext) {
    while !context.is_cancelled() {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

pub(crate) fn category(error: RemoteError) -> ErrorCategory {
    match error {
        RemoteError::PermissionDenied => ErrorCategory::PermissionDenied,
        RemoteError::InvalidReply | RemoteError::Unavailable => ErrorCategory::Unavailable,
        RemoteError::Cancelled => ErrorCategory::Cancelled,
        RemoteError::Timeout => ErrorCategory::Timeout,
        RemoteError::ResourceExhausted => ErrorCategory::ResourceExhausted,
    }
}
