//! 工具运行时询问的处理器测试：把询问转成审批请求，并把审批结果映射回询问结果。
pub mod support;
use codeagent_plugin_permission_approval::contracts::permission_approval::*;
use codeagent_plugin_permission_approval::contracts::services::permission_approval::PermissionApprovalService;
use codeagent_plugin_permission_approval::{
    ApprovalLimits, HandleToolExecuteAsk, ToolExecuteAskRequest, ToolExecuteAskResolution,
    ToolExecuteAskRoute,
};
use cordis_plugin_sdk::ServiceRef;
use serde_json::json;
use std::{future::Future, pin::Pin, sync::Arc};
use support::permission_approval::{TestClock, reply, scope};

/// 通过 Cordis 服务调用审批插件，供处理器使用。
struct ServiceApproval(ServiceRef<PermissionApprovalService>);
impl ManagePermissionApproval for ServiceApproval {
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
    fn reply_permission_approval(&self, r: ReplyAsk) -> ApprovalFuture<'_, ReplyReceipt> {
        Box::pin(async move {
            self.0
                .call_async(|s, _| async move { s.reply_permission_approval(r).await })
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

// 确认询问还在等待用户回复，没有提前得出结果。
async fn still_pending(
    future: &mut Pin<Box<dyn Future<Output = ToolExecuteAskResolution> + Send>>,
) {
    std::future::poll_fn(|cx| {
        assert!(future.as_mut().poll(cx).is_pending());
        std::task::Poll::Ready(())
    })
    .await;
}
fn pending_query() -> PendingAskQuery {
    PendingAskQuery {
        scope: scope(),
        after: None,
        limit: 10,
    }
}
fn ask_request(call_id: &str) -> ToolExecuteAskRequest {
    ToolExecuteAskRequest {
        subject: "alice".into(),
        workspace: Some("w".into()),
        session: Some("s".into()),
        turn_id: Some("turn".into()),
        tool_name: "Bash".into(),
        arguments: json!({ "command": "git push" }),
        call_id: call_id.into(),
        reasons: vec!["规则没有匹配，需要确认".into()],
        agent: None,
        identity: None,
        directory: None,
    }
}

fn start(
    handler: &HandleToolExecuteAsk,
    request: ToolExecuteAskRequest,
) -> Pin<Box<dyn Future<Output = ToolExecuteAskResolution> + Send>> {
    match handler.route(request) {
        ToolExecuteAskRoute::Handle(future) => future,
        ToolExecuteAskRoute::Next => panic!("handler should take over"),
    }
}

/// SDV for an approved tool ask.
/// # Brief
/// The handler creates one approval request; approving it resolves the ask as Allow.
#[tokio::test]
async fn sdv_tool_ask_allow() {
    let rt = support::permission_evaluate::runtime();
    let (owner, m) = support::permission_approval::mount(
        &rt.context(),
        Arc::new(TestClock::default()),
        ApprovalLimits::default(),
    )
    .await;
    let handler = HandleToolExecuteAsk::new(
        Arc::new(ServiceApproval(
            rt.context().get::<PermissionApprovalService>().unwrap(),
        )),
        None,
    );
    let mut pending = start(&handler, ask_request("call-1"));
    still_pending(&mut pending).await;
    let page = m
        .get_pending_permission_asks(pending_query())
        .await
        .unwrap();
    assert_eq!(page.requests.len(), 1);
    assert!(
        page.requests[0].presentation.details["reasons"][0]
            .as_str()
            .is_some_and(|r| r.contains("需要确认"))
    );
    m.reply_permission_approval(reply(&page.requests[0].id, "r", ReplyChoice::Once))
        .await
        .unwrap();
    assert_eq!(pending.await, ToolExecuteAskResolution::Allow { feedback: None });
    owner.dispose().await.unwrap();
}

/// SDV for a rejected tool ask.
/// # Brief
/// Rejecting the approval request resolves the ask as Rejected.
#[tokio::test]
async fn sdv_tool_ask_rejected() {
    let rt = support::permission_evaluate::runtime();
    let (owner, m) = support::permission_approval::mount(
        &rt.context(),
        Arc::new(TestClock::default()),
        ApprovalLimits::default(),
    )
    .await;
    let handler = HandleToolExecuteAsk::new(
        Arc::new(ServiceApproval(
            rt.context().get::<PermissionApprovalService>().unwrap(),
        )),
        None,
    );
    let mut pending = start(&handler, ask_request("call-1"));
    still_pending(&mut pending).await;
    let id = m
        .get_pending_permission_asks(pending_query())
        .await
        .unwrap()
        .requests[0]
        .id
        .clone();
    m.reply_permission_approval(reply(&id, "r", ReplyChoice::Reject))
        .await
        .unwrap();
    assert_eq!(
        pending.await,
        ToolExecuteAskResolution::Rejected {
            reason: "用户拒绝了这次操作".into()
        }
    );
    let _ = scope();
    owner.dispose().await.unwrap();
}

/// SDV for a cancelled tool ask.
/// # Brief
/// Cancelling the approval request resolves the ask as Cancelled.
#[tokio::test]
async fn sdv_tool_ask_cancelled() {
    let rt = support::permission_evaluate::runtime();
    let (owner, m) = support::permission_approval::mount(
        &rt.context(),
        Arc::new(TestClock::default()),
        ApprovalLimits::default(),
    )
    .await;
    let handler = HandleToolExecuteAsk::new(
        Arc::new(ServiceApproval(
            rt.context().get::<PermissionApprovalService>().unwrap(),
        )),
        None,
    );
    let mut pending = start(&handler, ask_request("call-1"));
    still_pending(&mut pending).await;
    let id = m
        .get_pending_permission_asks(pending_query())
        .await
        .unwrap()
        .requests[0]
        .id
        .clone();
    m.cancel_permission_ask(CancelAsk {
        request_id: id,
        command_id: "cancel".into(),
    })
    .await
    .unwrap();
    assert_eq!(pending.await, ToolExecuteAskResolution::Cancelled);
    owner.dispose().await.unwrap();
}

/// SDV for cascading cancellation of tool asks.
/// # Brief
/// Rejecting one tool ask cancels the other pending ask in the same session, which resolves as Cancelled.
#[tokio::test]
async fn sdv_tool_ask_cascade() {
    let rt = support::permission_evaluate::runtime();
    let (owner, m) = support::permission_approval::mount(
        &rt.context(),
        Arc::new(TestClock::default()),
        ApprovalLimits::default(),
    )
    .await;
    let handler = HandleToolExecuteAsk::new(
        Arc::new(ServiceApproval(
            rt.context().get::<PermissionApprovalService>().unwrap(),
        )),
        None,
    );
    let mut first = start(&handler, ask_request("call-1"));
    let mut second = start(&handler, ask_request("call-2"));
    still_pending(&mut first).await;
    still_pending(&mut second).await;
    let items = m
        .get_pending_permission_asks(pending_query())
        .await
        .unwrap()
        .requests;
    assert_eq!(items.len(), 2);
    let rejected = items
        .iter()
        .find(|item| item.correlation.operation_id == "call-1")
        .unwrap()
        .id
        .clone();
    m.reply_permission_approval(reply(&rejected, "r", ReplyChoice::Reject))
        .await
        .unwrap();
    assert_eq!(
        first.await,
        ToolExecuteAskResolution::Rejected {
            reason: "用户拒绝了这次操作".into()
        }
    );
    assert_eq!(second.await, ToolExecuteAskResolution::Cancelled);
    owner.dispose().await.unwrap();
}

/// SDV for repeated asks of the same tool call.
/// # Brief
/// Two asks for the same call share one approval request; one reply resolves both.
#[tokio::test]
async fn sdv_tool_ask_repeated_call() {
    let rt = support::permission_evaluate::runtime();
    let (owner, m) = support::permission_approval::mount(
        &rt.context(),
        Arc::new(TestClock::default()),
        ApprovalLimits::default(),
    )
    .await;
    let handler = HandleToolExecuteAsk::new(
        Arc::new(ServiceApproval(
            rt.context().get::<PermissionApprovalService>().unwrap(),
        )),
        None,
    );
    let mut a = start(&handler, ask_request("call-1"));
    let mut b = start(&handler, ask_request("call-1"));
    still_pending(&mut a).await;
    still_pending(&mut b).await;
    let items = m
        .get_pending_permission_asks(pending_query())
        .await
        .unwrap()
        .requests;
    assert_eq!(items.len(), 1);
    m.reply_permission_approval(reply(&items[0].id, "r", ReplyChoice::Once))
        .await
        .unwrap();
    assert_eq!(a.await, ToolExecuteAskResolution::Allow { feedback: None });
    assert_eq!(b.await, ToolExecuteAskResolution::Allow { feedback: None });
    owner.dispose().await.unwrap();
}

/// SDV for the synchronous routing decision.
/// # Brief
/// Without a session the handler passes the ask on; with a session it takes over without side effects.
#[tokio::test]
async fn sdv_tool_ask_route() {
    let rt = support::permission_evaluate::runtime();
    let (owner, m) = support::permission_approval::mount(
        &rt.context(),
        Arc::new(TestClock::default()),
        ApprovalLimits::default(),
    )
    .await;
    let handler = HandleToolExecuteAsk::new(
        Arc::new(ServiceApproval(
            rt.context().get::<PermissionApprovalService>().unwrap(),
        )),
        None,
    );
    let mut no_session = ask_request("call-1");
    no_session.session = None;
    assert!(matches!(
        handler.route(no_session),
        ToolExecuteAskRoute::Next
    ));
    assert!(matches!(
        handler.route(ask_request("call-1")),
        ToolExecuteAskRoute::Handle(_)
    ));
    // 路由判断本身不创建审批请求。
    assert!(
        m.get_pending_permission_asks(pending_query())
            .await
            .unwrap()
            .requests
            .is_empty()
    );
    owner.dispose().await.unwrap();
}

/// SDV for "always allow" on a tool ask.
/// # Brief
/// A tool ask offers "always"; approving it with always downgrades to once when no settings writer is
/// mounted, still resolves the ask as Allow and records the downgrade.
#[tokio::test]
async fn sdv_tool_ask_always_downgrades_without_settings_writer() {
    let rt = support::permission_evaluate::runtime();
    support::session::mount(&rt.context()).await;
    // 这个测试需要插件内置的“始终允许”授权处理器。
    let owner = rt
        .context()
        .spawn(
            cordis_plugin_sdk::PreparedPlugin::prepare(
                codeagent_plugin_permission_approval::PermissionApprovalPlugin,
                codeagent_plugin_permission_approval::ApprovalConfig::default(),
            )
            .unwrap(),
        )
        .await
        .unwrap();
    let m = support::permission_approval::TestManager(
        rt.context().get::<PermissionApprovalService>().unwrap(),
    );
    let handler = HandleToolExecuteAsk::new(
        Arc::new(ServiceApproval(
            rt.context().get::<PermissionApprovalService>().unwrap(),
        )),
        None,
    );
    let mut pending = start(&handler, ask_request("call-always"));
    still_pending(&mut pending).await;
    let page = m
        .get_pending_permission_asks(pending_query())
        .await
        .unwrap();
    assert!(
        page.requests[0]
            .allowed_replies
            .contains(&ReplyChoice::Always)
    );
    m.reply_permission_approval(reply(&page.requests[0].id, "r", ReplyChoice::Always))
        .await
        .unwrap();
    assert_eq!(pending.await, ToolExecuteAskResolution::Allow { feedback: None });
    let stored = m
        .get_permission_ask(page.requests[0].id.clone())
        .await
        .unwrap();
    assert_eq!(stored.state, AskState::Approved);
    assert!(stored.was_downgraded);
    owner.dispose().await.unwrap();
}

#[tokio::test]
async fn dropping_tool_waiter_withdraws_only_its_own_pending_request() {
    let rt = support::permission_evaluate::runtime();
    let (owner, m) = support::permission_approval::mount(
        &rt.context(),
        Arc::new(TestClock::default()),
        ApprovalLimits::default(),
    )
    .await;
    let handler = HandleToolExecuteAsk::new(
        Arc::new(ServiceApproval(
            rt.context().get::<PermissionApprovalService>().unwrap(),
        )),
        None,
    );
    let mut pending = start(&handler, ask_request("interrupted"));
    still_pending(&mut pending).await;
    let id = m
        .get_pending_permission_asks(pending_query())
        .await
        .unwrap()
        .requests[0]
        .id
        .clone();
    let mut duplicate = start(&handler, ask_request("interrupted"));
    still_pending(&mut duplicate).await;
    drop(duplicate);
    let mut other = start(&handler, ask_request("unrelated"));
    still_pending(&mut other).await;
    tokio::task::yield_now().await;
    assert_eq!(
        m.count_pending_permission_asks("s".into()).await.unwrap(),
        2
    );
    drop(pending);
    let outcome = tokio::time::timeout(
        std::time::Duration::from_secs(2),
        m.wait_permission_approval(id.clone()),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(outcome.state, AskState::Cancelled);
    assert!(matches!(
        m.reply_permission_approval(reply(&id, "late", ReplyChoice::Once))
            .await,
        Err(ApprovalError::AlreadyFinalized(AskState::Cancelled))
    ));
    let rows = m
        .get_pending_permission_asks(pending_query())
        .await
        .unwrap()
        .requests;
    assert_eq!(rows.len(), 1);
    m.reply_permission_approval(reply(&rows[0].id, "other", ReplyChoice::Once))
        .await
        .unwrap();
    assert_eq!(other.await, ToolExecuteAskResolution::Allow { feedback: None });
    owner.dispose().await.unwrap();
}

#[tokio::test]
async fn withdrawn_bridge_closes_pending_even_while_the_listener_is_alive() {
    use core_runtime_services::recovery::{ApprovalBridge, ApprovalStatus, with_approval_bridge};
    let rt = support::permission_evaluate::runtime();
    let (owner, m) = support::permission_approval::mount(
        &rt.context(),
        Arc::new(TestClock::default()),
        ApprovalLimits::default(),
    )
    .await;
    let handler = HandleToolExecuteAsk::new(
        Arc::new(ServiceApproval(
            rt.context().get::<PermissionApprovalService>().unwrap(),
        )),
        None,
    );
    let bridge = ApprovalBridge::new(None, |proof| {
        if proof.is_some() {
            ApprovalStatus::Pending
        } else {
            ApprovalStatus::Resolved
        }
    });
    assert!(bridge.bind_ask(
        json!({"session":"s", "workspace":"w", "subject":"alice", "id":"abort"}),
        std::time::Instant::now() + std::time::Duration::from_secs(30)
    ));
    let mut pending = start(&handler, ask_request("abort"));
    with_approval_bridge(Some(bridge.clone()), still_pending(&mut pending)).await;
    let id = m
        .get_pending_permission_asks(pending_query())
        .await
        .unwrap()
        .requests[0]
        .id
        .clone();
    assert!(bridge.status() == ApprovalStatus::Pending);
    // Do not poll or drop the original listener until a separate observer
    // has seen the request close.
    assert!(bridge.disarm());
    let outcome = tokio::time::timeout(
        std::time::Duration::from_secs(2),
        m.wait_permission_approval(id.clone()),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(outcome.state, AskState::Cancelled);
    assert_eq!(pending.await, ToolExecuteAskResolution::Cancelled);
    assert!(matches!(
        m.reply_permission_approval(reply(&id, "late", ReplyChoice::Once))
            .await,
        Err(ApprovalError::AlreadyFinalized(AskState::Cancelled))
    ));
    assert!(!bridge.admitted());
    owner.dispose().await.unwrap();
}

#[test]
fn withdrawal_before_or_after_binding_releases_only_once_outside_bridge_locks() {
    use core_runtime_services::recovery::{ApprovalBridge, ApprovalStatus};
    use std::sync::atomic::{AtomicUsize, Ordering};
    for early in [false, true] {
        for invalid in [false, true] {
            let bridge = ApprovalBridge::new(None, |proof| {
                if proof.is_some() {
                    ApprovalStatus::Pending
                } else {
                    ApprovalStatus::Resolved
                }
            });
            assert!(bridge.arm(json!({})));
            let seen = Arc::new(AtomicUsize::new(0));
            let count = seen.clone();
            let current = bridge.clone();
            let withdraw = || {
                if invalid {
                    bridge.invalidate();
                } else {
                    assert!(bridge.disarm());
                }
            };
            if early {
                withdraw();
            }
            bridge.on_withdrawal(move || {
                // A callback may immediately query the journal state again.
                assert!(
                    current.status()
                        == if invalid {
                            ApprovalStatus::Invalid
                        } else {
                            ApprovalStatus::Resolved
                        }
                );
                count.fetch_add(1, Ordering::SeqCst);
            });
            withdraw();
            withdraw();
            assert_eq!(seen.load(Ordering::SeqCst), 1);
            assert!(!bridge.settle_approval(true));
            assert!(!bridge.admitted());
        }
    }
}
