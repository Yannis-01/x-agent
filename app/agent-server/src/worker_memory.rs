//! 在已认证的原生 Worker 路由上执行一次只读记忆排序。

use crate::{
    memory_ranker::{blocking_within, indices},
    worker_route::{VerifiedWorkerRoute, cancelled},
};
use agent_contracts::CallContext;
use agent_worker_host_contracts::remote::RemoteError;
use agent_worker_protocol::worker::InvokeRequest;
use std::future::pending;
use tokio::time::timeout_at;

#[derive(Clone)]
pub(crate) struct VerifiedWorkerMemory {
    route: VerifiedWorkerRoute,
}

impl VerifiedWorkerMemory {
    pub(crate) fn new(route: VerifiedWorkerRoute) -> Self {
        Self { route }
    }

    pub(crate) fn package_digest(&self) -> [u8; 32] {
        self.route.identity.config_digest
    }

    pub(crate) fn has_leases(&self) -> bool {
        self.route.has_leases()
    }

    pub(crate) fn is_ready(&self) -> bool {
        self.route.is_ready()
    }

    pub(crate) async fn rank(
        &self,
        context: &CallContext,
        request: InvokeRequest,
        count: usize,
    ) -> Option<Vec<usize>> {
        let route = self.route.clone();
        let scope = context.clone();
        let permit = blocking_within(context, move || route.try_read_dispatch_permit(&scope))
            .await?
            .ok()?;
        let deadline = context.deadline.into();
        let invocation =
            self.route
                .remote
                .invoke_validated(request, deadline, pending(), move |reply| {
                    indices(reply.as_bytes(), count).ok_or(RemoteError::InvalidReply)
                });
        // 显式取消或超时后退出排序。Worker Host 在后台确认取消并管理调用租约。
        let ranked = tokio::select! {
            biased;
            () = cancelled(context) => return None,
            outcome = timeout_at(deadline, invocation) => outcome.ok()?.ok()?,
        };
        // IPC 在共享许可内完成。撤销独占发布后，只能进入宿主的结果复核。
        drop(permit);
        self.require_available(context).await?;
        Some(ranked)
    }

    async fn require_available(&self, context: &CallContext) -> Option<()> {
        let route = self.route.clone();
        let invocation = context.clone();
        // 撤销账本读取可能阻塞。前后两次核验都纳入相同检索预算。
        blocking_within(context, move || route.validate(&invocation))
            .await?
            .ok()
    }
}
