use cordis_rs::{
    AnyListenerRegistration, CallbackError, Context, Event, EventRouting, FiberHandle, FiberState,
    Listener, ListenerKind, ListenerOptions, ListenerRegistrationError, ListenerReplacementError,
    PluginRunContext, PreparedPlugin, ResourceError, Runtime, sdk::FunctionPlugin,
};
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
    const NAME: &'static str = "any-listen.ping";
    type Args = u32;
    type Output = u32;
}
struct Text;
impl Event for Text {
    const NAME: &'static str = "any-listen.text";
    type Args = String;
    type Output = String;
}
async fn scope(context: Context) -> (FiberHandle, PluginRunContext) {
    let output = Arc::new(Mutex::new(None));
    let captured = output.clone();
    let owner = context
        .spawn(
            PreparedPlugin::prepare(
                FunctionPlugin::new("any-listen", move |scope: PluginRunContext, _: Arc<()>| {
                    *captured.lock().unwrap() = Some(scope);
                    async { Ok::<_, Infallible>(()) }
                }),
                (),
            )
            .unwrap(),
        )
        .await
        .unwrap();
    let scope = output.lock().unwrap().take().unwrap();
    (owner, scope)
}
#[tokio::test]
async fn a_common_check_reads_event_metadata_and_replaces_only_a_matching_callback_type() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let (owner, target) = scope(root.clone().with_extension(9u32)).await;
    let seen = Arc::new(Mutex::new(Vec::new()));
    let recorded = seen.clone();
    let expected = owner.id();
    target
        .on_any_listen(ListenerOptions::global(), move |request| {
            assert_eq!(request.context().fiber().unwrap().id(), expected);
            assert_eq!(*request.context().extension::<u32>().unwrap(), 9);
            request
                .context()
                .select::<Ping>(EventRouting::Broadcast)
                .unwrap();
            recorded.lock().unwrap().push(request.event_name());
            if request.is_event::<Ping>() {
                assert!(request.listener::<Ping>().is_some());
                assert!(request.listener::<Text>().is_none());
                Ok(request
                    .with_listener::<Ping>(Listener::responder_sync(|_, value| {
                        Ok(Some(value + 1))
                    }))?
                    .with_options(ListenerOptions::global().priority(8)))
            } else {
                assert!(request.is_event::<Text>());
                Ok(request)
            }
        })
        .unwrap();
    target
        .listen::<Ping>(
            ListenerOptions::global(),
            Listener::observer_sync(|_, _| panic!("replaced callback")),
        )
        .unwrap();
    target
        .listen::<Text>(
            ListenerOptions::global(),
            Listener::responder_sync(|_, value| Ok(Some(value))),
        )
        .unwrap();
    assert_eq!(
        root.query::<Ping>(EventRouting::Broadcast, 2)
            .await
            .unwrap(),
        Some(3)
    );
    assert_eq!(
        root.query::<Text>(EventRouting::Broadcast, "kept".into())
            .await
            .unwrap(),
        Some("kept".into())
    );
    let metadata = root
        .select::<Ping>(EventRouting::Broadcast)
        .unwrap()
        .listeners()
        .next()
        .unwrap();
    assert_eq!(metadata.kind(), ListenerKind::SyncResponder);
    assert_eq!(metadata.priority(), 8);
    assert_eq!(*seen.lock().unwrap(), [Ping::NAME, Text::NAME]);
    owner.dispose().await.unwrap();
}
#[tokio::test]
async fn common_and_typed_registration_checks_share_priority_and_updated_options() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let (owner, target) = scope(root.clone()).await;
    let order = Arc::new(Mutex::new(Vec::new()));
    let seen = order.clone();
    target
        .on_any_listen(ListenerOptions::global().priority(10), move |request| {
            seen.lock().unwrap().push(1);
            Ok(request.with_options(ListenerOptions::global().priority(4)))
        })
        .unwrap();
    let seen = order.clone();
    target
        .on_listen::<Ping, _>(ListenerOptions::global(), move |request| {
            assert_eq!(request.options().priority_value(), 4);
            seen.lock().unwrap().push(2);
            Ok(request)
        })
        .unwrap();
    let seen = order.clone();
    target
        .on_any_listen(ListenerOptions::global().priority(-10), move |request| {
            assert_eq!(request.options().priority_value(), 4);
            seen.lock().unwrap().push(3);
            Ok(request)
        })
        .unwrap();
    target
        .listen::<Ping>(
            ListenerOptions::global(),
            Listener::observer_sync(|_, _| Ok(())),
        )
        .unwrap();
    assert_eq!(*order.lock().unwrap(), [1, 2, 3]);
    owner.dispose().await.unwrap();
}
#[tokio::test]
async fn replacing_a_listener_with_another_event_type_preserves_the_type_error() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let (owner, target) = scope(root.clone()).await;
    target
        .on_any_listen(ListenerOptions::global(), |request| {
            Ok(request.with_listener::<Text>(Listener::observer_sync(|_, _| Ok(())))?)
        })
        .unwrap();
    let error = target
        .listen::<Ping>(
            ListenerOptions::global(),
            Listener::observer_sync(|_, _| Ok(())),
        )
        .unwrap_err();
    let ResourceError::ListenerPolicy(ListenerRegistrationError::Rejected(error)) = error else {
        panic!("wrong error")
    };
    let original = error
        .source()
        .unwrap()
        .downcast_ref::<ListenerReplacementError>()
        .unwrap();
    assert!(original.expected_type().ends_with("Ping"));
    assert!(original.received_type().ends_with("Text"));
    assert!(
        root.select::<Ping>(EventRouting::Broadcast)
            .unwrap()
            .is_empty()
    );
    owner.dispose().await.unwrap();
}
#[tokio::test]
async fn a_common_check_cannot_replay_a_registration_from_another_event() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let (owner, target) = scope(root.clone()).await;
    let previous = Mutex::new(None);
    target
        .on_any_listen(ListenerOptions::global(), move |request| {
            let mut previous = previous.lock().unwrap();
            if let Some(saved) = previous.take() {
                return Ok(saved);
            }
            *previous = Some(request);
            Err(CallbackError::new("hold registration"))
        })
        .unwrap();
    assert!(
        target
            .listen::<Ping>(
                ListenerOptions::global(),
                Listener::observer_sync(|_, _| Ok(()))
            )
            .is_err()
    );
    assert!(matches!(
        target.listen::<Text>(
            ListenerOptions::global(),
            Listener::observer_sync(|_, _| Ok(()))
        ),
        Err(ResourceError::ListenerPolicy(
            ListenerRegistrationError::WrongRequest
        ))
    ));
    assert!(
        root.select::<Ping>(EventRouting::Broadcast)
            .unwrap()
            .is_empty()
    );
    assert!(
        root.select::<Text>(EventRouting::Broadcast)
            .unwrap()
            .is_empty()
    );
    owner.dispose().await.unwrap();
}
#[tokio::test]
async fn scoped_registration_checks_skip_sibling_plugins() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let (guardian, guard) = scope(root.clone()).await;
    let (inside, child) = scope(guard.context().clone()).await;
    let (outside, sibling) = scope(root).await;
    let calls = Arc::new(AtomicUsize::new(0));
    let count = calls.clone();
    let expected = inside.id();
    guard
        .on_any_listen(ListenerOptions::scoped(), move |request| {
            assert_eq!(request.context().fiber().unwrap().id(), expected);
            count.fetch_add(1, Ordering::Relaxed);
            Ok(request)
        })
        .unwrap();
    child
        .listen::<Ping>(
            ListenerOptions::global(),
            Listener::observer_sync(|_, _| Ok(())),
        )
        .unwrap();
    sibling
        .listen::<Text>(
            ListenerOptions::global(),
            Listener::observer_sync(|_, _| Ok(())),
        )
        .unwrap();
    assert_eq!(calls.load(Ordering::Relaxed), 1);
    inside.dispose().await.unwrap();
    outside.dispose().await.unwrap();
    guardian.dispose().await.unwrap();
}
#[tokio::test]
async fn once_is_consumed_by_the_first_registration_of_any_event_type() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let (owner, target) = scope(root).await;
    let calls = Arc::new(AtomicUsize::new(0));
    let count = calls.clone();
    target
        .on_any_listen(ListenerOptions::global().once(), move |request| {
            count.fetch_add(1, Ordering::Relaxed);
            Ok(request)
        })
        .unwrap();
    target
        .listen::<Ping>(
            ListenerOptions::global(),
            Listener::observer_sync(|_, _| Ok(())),
        )
        .unwrap();
    target
        .listen::<Text>(
            ListenerOptions::global(),
            Listener::observer_sync(|_, _| Ok(())),
        )
        .unwrap();
    assert_eq!(calls.load(Ordering::Relaxed), 1);
    tokio::time::timeout(Duration::from_secs(2), async {
        while owner.get_effects().len() != 2 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    owner.dispose().await.unwrap();
}
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn retirement_removes_the_common_registration_check_and_waits_for_a_running_call() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let (guardian, guard) = scope(root.clone()).await;
    let (owner, target) = scope(root).await;
    let (start, entered) = tokio::sync::oneshot::channel();
    let start = Mutex::new(Some(start));
    let (released, release) = std::sync::mpsc::channel();
    let release = Mutex::new(release);
    guard
        .on_any_listen(ListenerOptions::global(), move |request| {
            start.lock().unwrap().take().unwrap().send(()).unwrap();
            release.lock().unwrap().recv().unwrap();
            Ok(request)
        })
        .unwrap();
    let issuing = target.clone();
    let active = tokio::task::spawn_blocking(move || {
        issuing.listen::<Ping>(
            ListenerOptions::global(),
            Listener::observer_sync(|_, _| Ok(())),
        )
    });
    entered.await.unwrap();
    guardian.request_retire();
    tokio::time::timeout(Duration::from_secs(2), async {
        while guardian.state().state != FiberState::Unloading {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert!(guardian.dispose_report().is_none());
    target
        .listen::<Text>(
            ListenerOptions::global(),
            Listener::observer_sync(|_, _| Ok(())),
        )
        .unwrap();
    released.send(()).unwrap();
    active.await.unwrap().unwrap();
    guardian.retire().await.unwrap();
    owner.dispose().await.unwrap();
}
#[tokio::test]
async fn loading_and_failed_plugins_do_not_publish_common_registration_checks() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let (owner, target) = scope(root.clone()).await;
    let entered = Arc::new(tokio::sync::Notify::new());
    let resume = Arc::new(tokio::sync::Notify::new());
    let (start, finish) = (entered.clone(), resume.clone());
    let plugin = FunctionPlugin::new(
        "failed-any-listen",
        move |scope: PluginRunContext, _: Arc<()>| {
            let (start, finish) = (start.clone(), finish.clone());
            async move {
                scope
                    .on_any_listen(ListenerOptions::global(), |_: AnyListenerRegistration| {
                        Err(CallbackError::new("uncommitted"))
                    })
                    .unwrap();
                start.notify_one();
                finish.notified().await;
                Err::<(), _>(CallbackError::new("fixture failure"))
            }
        },
    );
    let mounting = tokio::spawn(async move {
        root.spawn(PreparedPlugin::prepare(plugin, ()).unwrap())
            .await
            .unwrap()
    });
    entered.notified().await;
    target
        .listen::<Ping>(
            ListenerOptions::global(),
            Listener::observer_sync(|_, _| Ok(())),
        )
        .unwrap();
    resume.notify_one();
    let failed = mounting.await.unwrap();
    assert_eq!(failed.state().state, FiberState::Failed);
    target
        .listen::<Text>(
            ListenerOptions::global(),
            Listener::observer_sync(|_, _| Ok(())),
        )
        .unwrap();
    failed.dispose().await.unwrap();
    owner.dispose().await.unwrap();
}
