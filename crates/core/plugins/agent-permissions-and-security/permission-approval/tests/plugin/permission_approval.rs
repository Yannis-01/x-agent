use crate::support::{permission_approval::*, permission_evaluate::runtime};
use codeagent_plugin_permission_approval::ApprovalLimits;
use codeagent_plugin_permission_approval::contracts::permission_approval::*;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

/// SDV for independently mounted approval.
/// # Brief
/// Create, get and list work without a permission plugin.
#[tokio::test]
async fn sdv_ask_independent() {
    let runtime = runtime();
    let (owner, m) = mount(
        &runtime.context(),
        Arc::new(TestClock::default()),
        ApprovalLimits::default(),
    )
    .await;
    let created = m.create_permission_ask(request("k")).await.unwrap();
    assert_eq!(
        m.get_permission_ask(created.request.id.clone())
            .await
            .unwrap(),
        created.request
    );
    let page = m
        .get_pending_permission_asks(PendingAskQuery {
            scope: scope(),
            after: None,
            limit: 1,
        })
        .await
        .unwrap();
    assert_eq!(page.requests.len(), 1);
    assert_eq!(page.requests.first(), Some(&created.request));
    owner.dispose().await.unwrap();
}

/// SDV for the explicitly ephemeral store.
/// # Brief
/// A newly mounted service contains none of the previous requests.
#[tokio::test]
async fn sdv_ask_memory_reset() {
    let runtime = runtime();
    let root = runtime.context();
    let clock = Arc::new(TestClock::default());
    let (first, m) = mount(&root, clock.clone(), ApprovalLimits::default()).await;
    let id = m
        .create_permission_ask(request("k"))
        .await
        .unwrap()
        .request
        .id;
    first.dispose().await.unwrap();
    let (second, new) = mount(&root, clock, ApprovalLimits::default()).await;
    assert!(matches!(
        new.get_permission_ask(id.clone()).await,
        Err(ApprovalError::NotFound)
    ));
    let fresh = new.create_permission_ask(request("k")).await.unwrap();
    assert_ne!(fresh.request.id, id);
    second.dispose().await.unwrap();
}

/// SDV for the closing business callback.
/// # Brief
/// Pending observers complete as Cancelled and the transition is published once.
#[tokio::test]
async fn sdv_ask_close_pending() {
    use cordis_plugin_sdk::{
        Listener, ListenerOptions, PluginRunContext, PreparedPlugin, sdk::FunctionPlugin,
    };
    use permission_contracts::events::{
        EventEnvelope, PermissionRequestOutcome, PermissionRequestResolved,
        PermissionRequestResolvedProperties,
    };
    let runtime = runtime();
    let root = runtime.context();
    let calls = Arc::new(AtomicUsize::new(0));
    let count = calls.clone();
    let observer = root
        .spawn(
            PreparedPlugin::prepare(
                FunctionPlugin::new(
                    "closing-events",
                    move |ctx: PluginRunContext, _: Arc<()>| {
                        let count = count.clone();
                        async move {
                            ctx.on::<PermissionRequestResolved>(
                                Listener::observer_sync(
                                    move |_,
                                          event: EventEnvelope<
                                        PermissionRequestResolvedProperties,
                                    >| {
                                        // 关闭时待处理的请求按取消结束。
                                        if event.properties.outcome
                                            == PermissionRequestOutcome::Cancelled
                                        {
                                            count.fetch_add(1, Ordering::SeqCst);
                                        }
                                        Ok(())
                                    },
                                )
                                .options(ListenerOptions::global()),
                            )
                            .unwrap();
                            Ok::<_, std::io::Error>(())
                        }
                    },
                ),
                (),
            )
            .unwrap(),
        )
        .await
        .unwrap();
    let (owner, m) = mount(
        &root,
        Arc::new(TestClock::default()),
        ApprovalLimits::default(),
    )
    .await;
    let id = m
        .create_permission_ask(request("k"))
        .await
        .unwrap()
        .request
        .id;
    let mut wait = Box::pin(m.wait_permission_approval(id));
    pending(wait.as_mut()).await;
    let (disposed, result) = tokio::join!(owner.dispose(), wait);
    disposed.unwrap();
    assert_eq!(result.unwrap().state, AskState::Cancelled);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    owner.dispose().await.unwrap();
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    observer.dispose().await.unwrap();
}
