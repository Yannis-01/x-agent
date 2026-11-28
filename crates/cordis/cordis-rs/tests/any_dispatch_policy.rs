use cordis_rs::{
    AnyDispatchRequest, CallbackError, DispatchArgumentError, DispatchCheckError, DispatchError,
    DispatchMode, Event, EventRouting, FiberHandle, FiberState, LifecycleError, Listener,
    ListenerOptions, PluginRunContext, PreparedPlugin, Runtime, sdk::FunctionPlugin,
};
use futures_util::FutureExt;
use std::{
    convert::Infallible,
    error::Error,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
struct Ping;
impl Event for Ping {
    const NAME: &'static str = "any-policy.ping";
    type Args = u32;
    type Output = u32;
}
struct Text;
impl Event for Text {
    const NAME: &'static str = "any-policy.text";
    type Args = String;
    type Output = String;
}
async fn scope(context: cordis_rs::Context) -> (FiberHandle, PluginRunContext) {
    let value = Arc::new(Mutex::new(None));
    let export = value.clone();
    let owner = context
        .spawn(
            PreparedPlugin::prepare(
                FunctionPlugin::new("any-policy", move |scope: PluginRunContext, _: Arc<()>| {
                    *export.lock().unwrap() = Some(scope);
                    async { Ok::<_, Infallible>(()) }
                }),
                (),
            )
            .unwrap(),
        )
        .await
        .unwrap();
    let scope = value.lock().unwrap().take().unwrap();
    (owner, scope)
}
#[tokio::test]
async fn a_shared_check_reads_different_argument_types_and_interleaves_with_typed_checks() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let (owner, scope) = scope(root.clone()).await;
    let trace = Arc::new(Mutex::new(Vec::new()));
    let recorded = trace.clone();
    scope
        .on_any_dispatch(ListenerOptions::global().priority(5), move |request| {
            recorded
                .lock()
                .unwrap()
                .push((request.event_name(), request.mode()));
            assert!(request.context().fiber().is_none());
            assert_eq!(request.routing(), &EventRouting::Broadcast);
            if request.is_event::<Ping>() {
                let value = *request.args::<u32>().unwrap() * 2;
                Ok(request.with_args(value)?)
            } else {
                assert!(request.is_event::<Text>());
                let value = request.args::<String>().unwrap().to_uppercase();
                Ok(request.with_args(value)?)
            }
        })
        .unwrap();
    scope
        .on_dispatch::<Ping, _>(ListenerOptions::global(), |request| {
            let value = *request.args() + 1;
            Ok(request.with_args(value))
        })
        .unwrap();
    scope
        .listen::<Ping>(
            ListenerOptions::global(),
            Listener::responder_sync(|_, value| Ok(Some(value))),
        )
        .unwrap();
    scope
        .listen::<Text>(
            ListenerOptions::global(),
            Listener::responder_sync(|_, value| Ok(Some(value))),
        )
        .unwrap();
    assert_eq!(
        root.query::<Ping>(EventRouting::Broadcast, 3)
            .await
            .unwrap(),
        Some(7)
    );
    assert_eq!(
        root.query::<Text>(EventRouting::Broadcast, "hello".into())
            .await
            .unwrap(),
        Some("HELLO".into())
    );
    assert_eq!(
        *trace.lock().unwrap(),
        [
            (Ping::NAME, DispatchMode::Serial),
            (Text::NAME, DispatchMode::Serial)
        ]
    );
    owner.dispose().await.unwrap();
}
#[tokio::test]
async fn replacing_an_argument_with_another_type_returns_the_original_type_error() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let (owner, scope) = scope(root.clone()).await;
    scope
        .on_any_dispatch(ListenerOptions::global(), |request| {
            Ok(request.with_args("wrong".to_owned())?)
        })
        .unwrap();
    let error = root
        .notify_serial::<Ping>(EventRouting::Broadcast, 1)
        .await
        .unwrap_err();
    let DispatchError::Check {
        reason: DispatchCheckError::Rejected(error),
        ..
    } = error
    else {
        panic!("wrong error")
    };
    let original = error
        .source()
        .unwrap()
        .downcast_ref::<DispatchArgumentError>()
        .unwrap();
    assert_eq!(original.expected_type(), "u32");
    assert!(original.received_type().contains("String"));
    owner.dispose().await.unwrap();
}
#[tokio::test]
async fn an_all_event_check_cannot_return_a_request_from_another_event_or_call() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let (owner, scope) = scope(root.clone()).await;
    let previous = Mutex::new(None);
    scope
        .on_any_dispatch(ListenerOptions::global(), move |request| {
            let mut previous = previous.lock().unwrap();
            if let Some(saved) = previous.take() {
                return Ok(saved);
            }
            *previous = Some(request);
            Err(CallbackError::new("hold first request"))
        })
        .unwrap();
    assert!(
        root.notify_serial::<Ping>(EventRouting::Broadcast, 1)
            .await
            .is_err()
    );
    assert!(matches!(
        root.notify_serial::<Text>(EventRouting::Broadcast, "next".into())
            .await,
        Err(DispatchError::Check {
            reason: DispatchCheckError::WrongRequest,
            ..
        })
    ));
    owner.dispose().await.unwrap();
}
struct PolicyLikeName;
impl Event for PolicyLikeName {
    const NAME: &'static str = "<all event dispatches>";
    type Args = u32;
    type Output = u32;
}
#[tokio::test]
async fn the_internal_all_event_registration_never_reserves_a_user_event_name() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let (owner, scope) = scope(root.clone()).await;
    scope
        .on_any_dispatch(ListenerOptions::global(), |request| {
            assert!(request.is_event::<PolicyLikeName>());
            let value = *request.args::<u32>().unwrap() * 2;
            Ok(request.with_args(value)?)
        })
        .unwrap();
    scope
        .on_dispatch::<PolicyLikeName, _>(ListenerOptions::global(), |request| {
            let value = *request.args() + 1;
            Ok(request.with_args(value))
        })
        .unwrap();
    scope
        .listen::<PolicyLikeName>(
            ListenerOptions::global(),
            Listener::responder_sync(|_, value| Ok(Some(value))),
        )
        .unwrap();
    assert_eq!(
        root.query::<PolicyLikeName>(EventRouting::Broadcast, 1)
            .await
            .unwrap(),
        Some(3)
    );
    owner.dispose().await.unwrap();
}
struct DropCounter(Arc<AtomicUsize>);
impl DropCounter {
    fn touch(&self) {}
}
impl Drop for DropCounter {
    fn drop(&mut self) {
        self.0.fetch_add(1, Ordering::Relaxed);
    }
}
#[tokio::test]
async fn once_is_shared_by_all_event_types_and_releases_captures_despite_retained_snapshots() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let (owner, scope) = scope(root.clone()).await;
    let dropped = Arc::new(AtomicUsize::new(0));
    let captured = DropCounter(dropped.clone());
    let calls = Arc::new(AtomicUsize::new(0));
    let count = calls.clone();
    scope
        .on_any_dispatch(ListenerOptions::global().once(), move |request| {
            captured.touch();
            count.fetch_add(1, Ordering::Relaxed);
            Ok(request)
        })
        .unwrap();
    let saved = root.select::<Ping>(EventRouting::Broadcast).unwrap();
    saved.clone().notify_serial(1).await.unwrap();
    root.notify_serial::<Text>(EventRouting::Broadcast, "other".into())
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(2), async {
        while dropped.load(Ordering::Relaxed) != 1 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert!(owner.get_effects().is_empty());
    saved.notify_serial(2).await.unwrap();
    assert_eq!(calls.load(Ordering::Relaxed), 1);
    owner.dispose().await.unwrap();
}
#[tokio::test]
async fn scope_filtering_and_actual_caller_information_apply_to_all_event_checks() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let (guardian, guard) = scope(root.clone()).await;
    let (inside, child) = scope(guard.context().clone()).await;
    let (outside, sibling) = scope(root).await;
    let calls = Arc::new(AtomicUsize::new(0));
    let count = calls.clone();
    let expected = inside.id();
    guard
        .on_any_dispatch(ListenerOptions::scoped(), move |request| {
            assert_eq!(request.context().fiber().unwrap().id(), expected);
            count.fetch_add(1, Ordering::Relaxed);
            Ok(request)
        })
        .unwrap();
    child
        .notify_serial::<Ping>(
            EventRouting::TargetAndAncestors(child.event_scope().clone()),
            1,
        )
        .await
        .unwrap();
    sibling
        .notify_serial::<Text>(
            EventRouting::TargetAndAncestors(sibling.event_scope().clone()),
            "outside".into(),
        )
        .await
        .unwrap();
    sibling
        .notify_serial::<Ping>(EventRouting::GlobalOnly, 1)
        .await
        .unwrap();
    assert_eq!(calls.load(Ordering::Relaxed), 1);
    inside.dispose().await.unwrap();
    outside.dispose().await.unwrap();
    guardian.dispose().await.unwrap();
}
#[tokio::test]
async fn recursion_across_different_events_is_rejected_and_the_check_keeps_its_owner_attribution() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let (owner, scope) = scope(root.clone()).await;
    let nested = root.clone();
    let own = owner.clone();
    scope
        .on_any_dispatch(ListenerOptions::global(), move |request| {
            assert!(matches!(
                own.settle().now_or_never().unwrap(),
                Err(LifecycleError::RecursiveWait)
            ));
            assert!(matches!(
                nested.emit_now::<Text>(EventRouting::Broadcast, "recursive".into()),
                Err(DispatchError::Check {
                    reason: DispatchCheckError::Recursive,
                    ..
                })
            ));
            Ok(request)
        })
        .unwrap();
    root.notify_serial::<Ping>(EventRouting::Broadcast, 1)
        .await
        .unwrap();
    owner.dispose().await.unwrap();
}
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn retirement_withdraws_the_all_event_index_and_waits_for_inflight_checks() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let (owner, scope) = scope(root.clone()).await;
    let (start, entered) = tokio::sync::oneshot::channel();
    let start = Mutex::new(Some(start));
    let (released, release) = std::sync::mpsc::channel();
    let release = Mutex::new(release);
    let calls = Arc::new(AtomicUsize::new(0));
    let count = calls.clone();
    scope
        .on_any_dispatch(ListenerOptions::global(), move |request| {
            // The owner may still be publishing its Active status. Block only
            // the issued Ping; count Text too so the post-retirement assertion
            // still proves that the all-event policy index was withdrawn.
            if !request.is_event::<Ping>() && !request.is_event::<Text>() {
                return Ok(request);
            }
            count.fetch_add(1, Ordering::Relaxed);
            if !request.is_event::<Ping>() {
                return Ok(request);
            }
            start.lock().unwrap().take().unwrap().send(()).unwrap();
            release.lock().unwrap().recv().unwrap();
            Ok(request)
        })
        .unwrap();
    let issuing = root.clone();
    let active =
        tokio::task::spawn_blocking(move || issuing.emit_now::<Ping>(EventRouting::Broadcast, 1));
    entered.await.unwrap();
    owner.request_retire();
    tokio::time::timeout(Duration::from_secs(2), async {
        while owner.state().state != FiberState::Unloading {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert!(owner.dispose_report().is_none());
    root.notify_serial::<Text>(EventRouting::Broadcast, "new".into())
        .await
        .unwrap();
    assert_eq!(calls.load(Ordering::Relaxed), 1);
    released.send(()).unwrap();
    active.await.unwrap().unwrap();
    owner.retire().await.unwrap();
}
#[tokio::test]
async fn loading_and_failed_plugins_do_not_publish_all_event_checks() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let entered = Arc::new(tokio::sync::Notify::new());
    let resume = Arc::new(tokio::sync::Notify::new());
    let (start, finish) = (entered.clone(), resume.clone());
    let plugin = FunctionPlugin::new(
        "failed-any-check",
        move |scope: PluginRunContext, _: Arc<()>| {
            let (start, finish) = (start.clone(), finish.clone());
            async move {
                scope
                    .on_any_dispatch(ListenerOptions::global(), |_: AnyDispatchRequest| {
                        Err(CallbackError::new("uncommitted"))
                    })
                    .unwrap();
                start.notify_one();
                finish.notified().await;
                Err::<(), _>(CallbackError::new("fixture failure"))
            }
        },
    );
    let issuing = root.clone();
    let loading = tokio::spawn(async move {
        issuing
            .spawn(PreparedPlugin::prepare(plugin, ()).unwrap())
            .await
            .unwrap()
    });
    entered.notified().await;
    root.notify_serial::<Ping>(EventRouting::Broadcast, 1)
        .await
        .unwrap();
    resume.notify_one();
    let failed = loading.await.unwrap();
    assert_eq!(failed.state().state, FiberState::Failed);
    root.notify_serial::<Text>(EventRouting::Broadcast, "after".into())
        .await
        .unwrap();
    failed.dispose().await.unwrap();
}
