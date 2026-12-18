use codeagent_plugin_permission_approval::contracts::permission_approval::*;
use codeagent_plugin_permission_approval::contracts::services::permission_approval::PermissionApprovalService;
use codeagent_plugin_permission_approval::{
    ApprovalConfig, ApprovalLimits, PermissionApprovalPlugin,
};
use cordis_plugin_sdk::{Context, FiberHandle, PreparedPlugin, ServiceRef};
use core_contracts::AgentIdentity;
use serde_json::json;
use std::{
    future::{Future, poll_fn},
    pin::Pin,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    task::Poll,
};

#[derive(Default)]
pub struct TestClock(pub AtomicU64);
impl TestClock {
    pub fn advance(&self, millis: u64) {
        self.0.fetch_add(millis, Ordering::SeqCst);
    }
}
impl ApprovalClock for TestClock {
    fn monotonic_ms(&self) -> u64 {
        self.0.load(Ordering::SeqCst)
    }
    fn wall_ms(&self) -> u64 {
        1_700_000_000_000 + self.monotonic_ms()
    }
}
pub fn scope() -> AskScope {
    AskScope {
        subject: "alice".into(),
        workspace: Some("w".into()),
        session: Some("s".into()),
        directory: None,
    }
}
pub fn request(key: &str) -> CreateAskRequest {
    CreateAskRequest {
        scope: scope(),
        idempotency_key: key.into(),
        correlation: AskCorrelation {
            category: "test".into(),
            operation_id: key.into(),
            binding_digest: [1; 32],
        },
        presentation: AskPresentation {
            title: "Confirm".into(),
            message: "Continue?".into(),
            details: json!(null),
        },
        timeout: None,
        always_plan: None,
        identity: None,
        extras: Default::default(),
    }
}

/// 一个子代理发起的询问：主会话与父级都指向根，自己的会话是 `child`。
pub fn subagent_request(key: &str) -> CreateAskRequest {
    let mut request = request(key);
    request.identity = Some(AgentIdentity {
        agent_id: "child".into(),
        main_agent_id: "root".into(),
        main_session_id: "s".into(),
        session_id: "child".into(),
        parent_agent_id: Some("root".into()),
        parent_session_id: Some("s".into()),
        ..AgentIdentity::default()
    });
    request
}
pub fn reply(id: &str, command: &str, choice: ReplyChoice) -> ReplyAsk {
    ReplyAsk {
        request_id: id.into(),
        command_id: command.into(),
        choice,
        message: None,
    }
}
pub struct TestManager(pub ServiceRef<PermissionApprovalService>);
impl ManagePermissionApproval for TestManager {
    fn create_permission_ask(&self, r: CreateAskRequest) -> ApprovalFuture<'_, CreateAskReceipt> {
        Box::pin(async move {
            self.0
                .call_async(|s, _| async move { s.create_permission_ask(r).await })
                .await
                .map_err(|_| ApprovalError::Unavailable)?
        })
    }
    fn get_permission_ask(&self, id: String) -> ApprovalFuture<'_, AskRequestView> {
        Box::pin(async move {
            self.0
                .call_async(|s, _| async move { s.get_permission_ask(id).await })
                .await
                .map_err(|_| ApprovalError::Unavailable)?
        })
    }
    fn get_pending_permission_asks(
        &self,
        q: PendingAskQuery,
    ) -> ApprovalFuture<'_, PendingAskPage> {
        Box::pin(async move {
            self.0
                .call_async(|s, _| async move { s.get_pending_permission_asks(q).await })
                .await
                .map_err(|_| ApprovalError::Unavailable)?
        })
    }
    fn count_pending_permission_asks(&self, session_id: String) -> ApprovalFuture<'_, usize> {
        Box::pin(async move {
            self.0
                .call_async(|s, _| async move { s.count_pending_permission_asks(session_id).await })
                .await
                .map_err(|_| ApprovalError::Unavailable)?
        })
    }
    fn list_pending_permissions(
        &self,
        q: ListPendingPermissionsQuery,
    ) -> ApprovalFuture<'_, PendingPermissions> {
        Box::pin(async move {
            self.0
                .call_async(|s, _| async move { s.list_pending_permissions(q).await })
                .await
                .map_err(|_| ApprovalError::Unavailable)?
        })
    }
    fn reply_permission_approval(&self, r: ReplyAsk) -> ApprovalFuture<'_, ReplyReceipt> {
        Box::pin(async move {
            self.0
                .call_async(|s, _| async move { s.reply_permission_approval(r).await })
                .await
                .map_err(|_| ApprovalError::Unavailable)?
        })
    }
    fn wait_permission_approval(&self, id: String) -> ApprovalFuture<'_, AskResolution> {
        Box::pin(async move {
            self.0
                .call_async(|s, _| async move { s.wait_permission_approval(id).await })
                .await
                .map_err(|_| ApprovalError::Unavailable)?
        })
    }
    fn cancel_permission_ask(&self, r: CancelAsk) -> ApprovalFuture<'_, CancelReceipt> {
        Box::pin(async move {
            self.0
                .call_async(|s, _| async move { s.cancel_permission_ask(r).await })
                .await
                .map_err(|_| ApprovalError::Unavailable)?
        })
    }
    fn cancel_scope_permission_asks(&self, s: AskScope) -> ApprovalFuture<'_, CancelScopeReceipt> {
        Box::pin(async move {
            self.0
                .call_async(
                    |backend, _| async move { backend.cancel_scope_permission_asks(s).await },
                )
                .await
                .map_err(|_| ApprovalError::Unavailable)?
        })
    }
}
pub async fn mount(
    root: &Context,
    clock: Arc<TestClock>,
    limits: ApprovalLimits,
) -> (FiberHandle, TestManager) {
    super::session::mount(root).await;
    let owner = root
        .spawn(
            PreparedPlugin::prepare(
                PermissionApprovalPlugin,
                // 这些测试自己挂载授权处理器，因此关闭插件内置的注册。
                ApprovalConfig {
                    clock,
                    limits,
                    register_builtin_effects: false,
                    ..ApprovalConfig::default()
                },
            )
            .unwrap(),
        )
        .await
        .unwrap();
    (
        owner,
        TestManager(root.get::<PermissionApprovalService>().unwrap()),
    )
}
pub async fn pending<F: Future>(mut future: Pin<&mut F>) {
    poll_fn(|cx| {
        assert!(matches!(future.as_mut().poll(cx), Poll::Pending));
        Poll::Ready(())
    })
    .await;
}
