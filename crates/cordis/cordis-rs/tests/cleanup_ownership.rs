use cordis_rs::{
    CleanupOwnershipError, Context, FiberHandle, ObservationFilter, ObservationKind,
    PluginRunContext, PreparedPlugin, Runtime, sdk::FunctionPlugin,
};
use std::{
    convert::Infallible,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
use tokio::sync::{Notify, oneshot};

async fn scope(context: Context) -> (FiberHandle, PluginRunContext) {
    let (sent, received) = oneshot::channel();
    let sent = Mutex::new(Some(sent));
    let plugin = FunctionPlugin::new(
        "cleanup-owner",
        move |scope: PluginRunContext, _: Arc<()>| {
            let sent = sent.lock().unwrap().take().unwrap();
            async move {
                sent.send(scope).ok().unwrap();
                Ok::<_, Infallible>(())
            }
        },
    );
    let fiber = context
        .spawn(PreparedPlugin::prepare(plugin, ()).unwrap())
        .await
        .unwrap();
    (fiber, received.await.unwrap())
}

#[tokio::test]
async fn cleanup_moves_to_another_plugin_without_running_when_the_old_owner_stops() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let (old, old_scope) = scope(runtime.context()).await;
    let (new, new_scope) = scope(runtime.context()).await;
    let cleanups = Arc::new(AtomicUsize::new(0));
    let count = cleanups.clone();
    let owned = old_scope
        .owned_cleanup("transfer-me", move || async move {
            count.fetch_add(1, Ordering::Relaxed);
            Ok::<_, Infallible>(())
        })
        .unwrap();
    let detached = owned.detach().unwrap();
    assert!(old_scope.get_effects().is_empty());
    old.dispose().await.unwrap();
    assert_eq!(cleanups.load(Ordering::Relaxed), 0);
    let adopted = new_scope.adopt_cleanup(detached).unwrap();
    assert_eq!(new_scope.get_effects().len(), 1);
    new.dispose().await.unwrap();
    assert!(adopted.is_disposed());
    adopted.dispose().await.unwrap();
    assert_eq!(cleanups.load(Ordering::Relaxed), 1);
}

#[tokio::test]
async fn dropping_a_detached_cleanup_starts_it_even_after_the_old_plugin_has_stopped() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let (owner, scope) = scope(runtime.context()).await;
    let (sent, received) = oneshot::channel();
    let detached = scope
        .owned_cleanup("drop-detached", move || async move {
            sent.send(()).unwrap();
            Ok::<_, Infallible>(())
        })
        .unwrap()
        .detach()
        .unwrap();
    owner.dispose().await.unwrap();
    assert!(!detached.is_disposed());
    drop(detached);
    tokio::time::timeout(Duration::from_secs(1), received)
        .await
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn failed_adoption_returns_the_cleanup_so_the_caller_can_retry_in_the_right_runtime() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let other_runtime = Runtime::new(tokio::runtime::Handle::current());
    let (owner, original) = scope(runtime.context()).await;
    let (closed, target) = scope(runtime.context()).await;
    let (foreign, foreign_scope) = scope(other_runtime.context()).await;
    closed.dispose().await.unwrap();
    let detached = original
        .owned_cleanup("retry", || async { Ok::<_, Infallible>(()) })
        .unwrap()
        .detach()
        .unwrap();
    let rejected = target.adopt_cleanup(detached).unwrap_err();
    assert_eq!(rejected.reason, CleanupOwnershipError::Closing);
    assert!(!rejected.cleanup.is_disposed());
    let rejected = foreign_scope.adopt_cleanup(rejected.cleanup).unwrap_err();
    assert_eq!(rejected.reason, CleanupOwnershipError::WrongRuntime);
    let adopted = original.adopt_cleanup(rejected.cleanup).unwrap();
    owner.dispose().await.unwrap();
    assert!(adopted.is_disposed());
    foreign.dispose().await.unwrap();
}

#[tokio::test]
async fn cancellation_of_a_dispose_wait_does_not_allow_an_already_started_cleanup_to_move() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let (owner, scope) = scope(runtime.context()).await;
    let entered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let (start, finish) = (entered.clone(), release.clone());
    let owned = scope
        .owned_cleanup("already-running", move || async move {
            start.notify_one();
            finish.notified().await;
            Ok::<_, Infallible>(())
        })
        .unwrap();
    let mut disposing = Box::pin(owned.dispose());
    tokio::select! { biased;
        () = entered.notified() => {},
        result = &mut disposing => panic!("cleanup unexpectedly finished: {result:?}"),
    }
    drop(disposing);
    let rejected = owned.detach().unwrap_err();
    assert_eq!(rejected.reason, CleanupOwnershipError::Disposing);
    release.notify_one();
    rejected.cleanup.dispose().await.unwrap();
    owner.dispose().await.unwrap();
}

#[tokio::test]
async fn repeated_transfers_keep_one_cleanup_record_and_execute_the_action_exactly_once() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let (first, first_scope) = scope(runtime.context()).await;
    let (second, second_scope) = scope(runtime.context()).await;
    let cleanups = Arc::new(AtomicUsize::new(0));
    let count = cleanups.clone();
    let mut owned = first_scope
        .owned_cleanup("many-transfers", move || async move {
            count.fetch_add(1, Ordering::Relaxed);
            Ok::<_, Infallible>(())
        })
        .unwrap();
    for index in 0..1000 {
        let target = if index % 2 == 0 {
            &second_scope
        } else {
            &first_scope
        };
        owned = target.adopt_cleanup(owned.detach().unwrap()).unwrap();
        assert_eq!(
            first_scope.get_effects().len() + second_scope.get_effects().len(),
            1
        );
    }
    second.dispose().await.unwrap();
    assert_eq!(cleanups.load(Ordering::Relaxed), 0);
    first.dispose().await.unwrap();
    assert!(owned.is_disposed());
    assert_eq!(cleanups.load(Ordering::Relaxed), 1);
}

#[tokio::test]
async fn adopted_cleanup_uses_its_new_registration_order_and_reports_failure_to_the_new_owner() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let (first, first_scope) = scope(runtime.context()).await;
    let (second, second_scope) = scope(runtime.context()).await;
    let order = Arc::new(Mutex::new(Vec::new()));
    let recorded = order.clone();
    second_scope
        .defer_sync("registered-earlier", move || {
            recorded.lock().unwrap().push("earlier");
            Ok::<_, Infallible>(())
        })
        .unwrap();
    let recorded = order.clone();
    let owned = first_scope
        .owned_cleanup("moved-failure", move || async move {
            recorded.lock().unwrap().push("moved");
            Err::<(), _>(std::io::Error::other("fixture moved cleanup failure"))
        })
        .unwrap();
    let adopted = second_scope.adopt_cleanup(owned.detach().unwrap()).unwrap();
    assert!(first.dispose().await.unwrap().cleanup_failures.is_empty());
    let report = second.dispose().await.unwrap();
    assert_eq!(*order.lock().unwrap(), ["moved", "earlier"]);
    assert_eq!(report.cleanup_failures.len(), 1);
    assert_eq!(report.cleanup_failures[0].label(), "moved-failure");
    assert!(adopted.dispose().await.is_err());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn racing_detach_with_plugin_stop_always_leaves_exactly_one_cleanup_owner() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let cleanups = Arc::new(AtomicUsize::new(0));
    for _ in 0..64 {
        let (owner, scope) = scope(runtime.context()).await;
        let (sent, received) = oneshot::channel();
        let count = cleanups.clone();
        let owned = scope
            .owned_cleanup("race-close", move || async move {
                count.fetch_add(1, Ordering::Relaxed);
                sent.send(()).unwrap();
                Ok::<_, Infallible>(())
            })
            .unwrap();
        let barrier = Arc::new(tokio::sync::Barrier::new(2));
        let starting = barrier.clone();
        let stop = tokio::spawn(async move {
            starting.wait().await;
            owner.dispose().await.unwrap()
        });
        barrier.wait().await;
        match owned.detach() {
            Ok(detached) => drop(detached),
            Err(rejected) => {
                assert_eq!(rejected.reason, CleanupOwnershipError::Closing);
                drop(rejected.cleanup);
            }
        }
        tokio::time::timeout(Duration::from_secs(1), received)
            .await
            .unwrap()
            .unwrap();
        stop.await.unwrap();
    }
    assert_eq!(cleanups.load(Ordering::Relaxed), 64);
}

#[derive(Debug)]
struct HostileDisplay;
impl std::fmt::Display for HostileDisplay {
    fn fmt(&self, _: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        panic!("formatting user cleanup errors is not safe");
    }
}
impl std::error::Error for HostileDisplay {}

#[tokio::test]
async fn an_unawaited_detached_cleanup_failure_is_reported_without_formatting_user_errors() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let (owner, scope) = scope(runtime.context()).await;
    let notified = Arc::new(Notify::new());
    let written = notified.clone();
    let _subscription = runtime
        .observations()
        .subscribe(ObservationFilter::All, move |record| {
            let written = written.clone();
            async move {
                if let ObservationKind::Log {
                    channel, message, ..
                } = &record.kind
                    && channel.as_ref() == "cordis.cleanup"
                {
                    assert!(message.contains("failed"));
                    written.notify_one();
                }
                Ok(())
            }
        });
    let detached = scope
        .owned_cleanup("failing-detached", || async {
            Err::<(), _>(HostileDisplay)
        })
        .unwrap()
        .detach()
        .unwrap();
    drop(detached);
    tokio::time::timeout(Duration::from_secs(1), notified.notified())
        .await
        .unwrap();
    owner.dispose().await.unwrap();
}
