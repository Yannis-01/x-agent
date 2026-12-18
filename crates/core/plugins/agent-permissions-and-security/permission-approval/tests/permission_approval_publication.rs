//! 等待方拿到结果时，让请求进入终态的这次提交必须已经发出对应事件。
pub mod support;
use codeagent_plugin_permission_approval::contracts::permission_approval::*;
use codeagent_plugin_permission_approval::contracts::services::permission_approval::PermissionApprovalService;
use codeagent_plugin_permission_approval::{
    ApprovalConfig, ApprovalLimits, PermissionApprovalPlugin,
};
use cordis_plugin_sdk::PreparedPlugin;
use std::sync::{
    Arc, Condvar, Mutex,
    atomic::{AtomicUsize, Ordering},
};
use support::permission_approval::{TestClock, TestManager, pending, reply, request};
use support::permission_evaluate::runtime;
use tokio::time::{Duration, timeout};

/// 发布 `Resolved` 事件时阻塞的事件出口，由测试决定它何时完成。
/// 最长阻塞一段时间，断言失败时不会让测试进程无法退出。
struct GatedSink {
    open: Mutex<bool>,
    changed: Condvar,
    resolved: AtomicUsize,
    published: Mutex<Vec<ApprovalEvent>>,
}
impl ApprovalEventSink for GatedSink {
    fn publish(&self, event: ApprovalEvent) {
        if matches!(event, ApprovalEvent::Resolved(_)) {
            self.resolved.fetch_add(1, Ordering::SeqCst);
            let mut open = self.open.lock().unwrap();
            while !*open {
                let (guarded, timed_out) = self
                    .changed
                    .wait_timeout(open, Duration::from_secs(5))
                    .unwrap();
                open = guarded;
                if timed_out.timed_out() {
                    break;
                }
            }
        }
        self.published.lock().unwrap().push(event);
    }
}

/// SDV for event delivery before the waiter resumes.
/// # Brief
/// On a multi-thread runtime, a reply whose Resolved event is still being published leaves the
/// waiter pending; once the sink completes, the waiter returns Approved and the event is recorded.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sdv_waiter_resumes_after_events_are_published() {
    let runtime = runtime();
    support::session::mount(&runtime.context()).await;
    let sink = Arc::new(GatedSink {
        open: Mutex::new(false),
        changed: Condvar::new(),
        resolved: AtomicUsize::new(0),
        published: Mutex::new(Vec::new()),
    });
    let owner = runtime
        .context()
        .spawn(
            PreparedPlugin::prepare(
                PermissionApprovalPlugin,
                ApprovalConfig {
                    clock: Arc::new(TestClock::default()),
                    limits: ApprovalLimits::default(),
                    register_builtin_effects: false,
                    events: Some(sink.clone()),
                    ..ApprovalConfig::default()
                },
            )
            .unwrap(),
        )
        .await
        .unwrap();
    let manager = TestManager(
        runtime
            .context()
            .get::<PermissionApprovalService>()
            .unwrap(),
    );

    let id = manager
        .create_permission_ask(request("k"))
        .await
        .unwrap()
        .request
        .id;
    let mut wait = Box::pin(manager.wait_permission_approval(id.clone()));
    pending(wait.as_mut()).await;

    // 回复提交后卡在发布事件上；此时等待方不能拿到结果。
    let service = manager.0.clone();
    let request_id = id.clone();
    let replying = tokio::spawn(async move {
        TestManager(service)
            .reply_permission_approval(reply(&request_id, "r", ReplyChoice::Once))
            .await
    });
    timeout(Duration::from_secs(5), async {
        while sink.resolved.load(Ordering::SeqCst) == 0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    let resumed_early = timeout(Duration::from_millis(300), wait.as_mut())
        .await
        .is_ok();

    // 放开发布后，等待方返回，事件也已经记录。
    *sink.open.lock().unwrap() = true;
    sink.changed.notify_all();
    assert!(
        !resumed_early,
        "the waiter resumed before the event was published"
    );
    let waited = timeout(Duration::from_secs(5), wait)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(waited.state, AskState::Approved);
    replying.await.unwrap().unwrap();
    assert!(
        sink.published
            .lock()
            .unwrap()
            .iter()
            .any(|event| matches!(event, ApprovalEvent::Resolved(view) if view.id == id))
    );

    owner.dispose().await.unwrap();
}
