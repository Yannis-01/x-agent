use cordis_rs::{
    Event, EventRouting, FiberHandle, FiberState, Listener, ListenerOptions, PluginRunContext,
    PreparedPlugin, Runtime, sdk::FunctionPlugin,
};
use std::{
    convert::Infallible,
    sync::{Arc, Mutex, Weak},
    time::Duration,
};
use tokio::sync::{Notify, oneshot};

struct Signal;
impl Event for Signal {
    const NAME: &'static str = "once-cleanup.signal";
    type Args = ();
    type Output = ();
}

async fn setup<F>(make: F) -> (Runtime, FiberHandle, PluginRunContext, Weak<()>)
where
    F: Fn(Arc<()>) -> Listener<Signal> + Send + Sync + 'static,
{
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let (sent, received) = oneshot::channel();
    let sent = Mutex::new(Some(sent));
    let plugin = FunctionPlugin::new("once-owner", move |scope: PluginRunContext, _: Arc<()>| {
        let retained = Arc::new(());
        let weak = Arc::downgrade(&retained);
        let callback = make(retained);
        let sent = sent.lock().unwrap().take().unwrap();
        async move {
            scope
                .on(callback.options(ListenerOptions::scoped().once()))
                .unwrap();
            sent.send((scope, weak)).ok().unwrap();
            Ok::<_, Infallible>(())
        }
    });
    let fiber = runtime
        .context()
        .spawn(PreparedPlugin::prepare(plugin, ()).unwrap())
        .await
        .unwrap();
    let (scope, retained) = received.await.unwrap();
    (runtime, fiber, scope, retained)
}

async fn released(scope: &PluginRunContext, retained: &Weak<()>) {
    tokio::time::timeout(Duration::from_secs(2), async {
        while !scope.get_effects().is_empty() || retained.upgrade().is_some() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("once callback and registration should be reclaimed");
}

#[tokio::test]
async fn once_releases_captures_while_plugin_and_old_dispatch_snapshot_stay_alive() {
    let (runtime, fiber, scope, retained) = setup(|capture| {
        Listener::observer_sync(move |_, ()| {
            std::hint::black_box(&capture);
            Ok(())
        })
    })
    .await;
    assert_eq!(scope.get_effects().len(), 1);
    let selected = runtime
        .context()
        .select::<Signal>(EventRouting::Broadcast)
        .unwrap();
    selected.clone().notify_serial(()).await.unwrap();
    released(&scope, &retained).await;
    assert_eq!(fiber.state().state, FiberState::Active);
    selected.notify_serial(()).await.unwrap();
    assert!(
        runtime
            .context()
            .select::<Signal>(EventRouting::Broadcast)
            .unwrap()
            .is_empty()
    );
    fiber.dispose().await.unwrap();
}

#[tokio::test]
async fn async_once_keeps_resources_and_remains_uncancelled_until_its_body_finishes() {
    let entered = Arc::new(Notify::new());
    let finish = Arc::new(Notify::new());
    let (start, end) = (entered.clone(), finish.clone());
    let (runtime, fiber, scope, retained) = setup(move |capture| {
        let (start, end) = (start.clone(), end.clone());
        Listener::observer(move |ctx, ()| {
            let (capture, start, end) = (capture.clone(), start.clone(), end.clone());
            async move {
                start.notify_one();
                end.notified().await;
                assert!(!ctx.is_cancelled());
                std::hint::black_box(capture);
                Ok(())
            }
        })
    })
    .await;
    let context = runtime.context();
    let call = tokio::spawn(async move {
        context
            .notify_serial::<Signal>(EventRouting::Broadcast, ())
            .await
    });
    entered.notified().await;
    assert_eq!(scope.get_effects().len(), 1);
    assert!(retained.upgrade().is_some());
    assert!(
        runtime
            .context()
            .select::<Signal>(EventRouting::Broadcast)
            .unwrap()
            .is_empty()
    );
    finish.notify_one();
    call.await.unwrap().unwrap();
    released(&scope, &retained).await;
    fiber.dispose().await.unwrap();
}

#[tokio::test]
async fn dropping_an_incomplete_once_call_still_reclaims_its_registration() {
    let entered = Arc::new(Notify::new());
    let start = entered.clone();
    let (runtime, fiber, scope, retained) = setup(move |capture| {
        let start = start.clone();
        Listener::observer(move |_, ()| {
            let (capture, start) = (capture.clone(), start.clone());
            async move {
                start.notify_one();
                std::future::pending::<()>().await;
                std::hint::black_box(capture);
                Ok(())
            }
        })
    })
    .await;
    let context = runtime.context();
    let call = tokio::spawn(async move {
        context
            .notify_serial::<Signal>(EventRouting::Broadcast, ())
            .await
    });
    entered.notified().await;
    call.abort();
    assert!(call.await.unwrap_err().is_cancelled());
    released(&scope, &retained).await;
    fiber.dispose().await.unwrap();
}

#[tokio::test]
async fn panicking_once_callback_does_not_leave_captured_resources_registered() {
    let (runtime, fiber, scope, retained) = setup(|capture| {
        Listener::observer_sync(move |_, ()| {
            std::hint::black_box(&capture);
            panic!("fixture callback failure")
        })
    })
    .await;
    assert!(
        runtime
            .context()
            .notify_serial::<Signal>(EventRouting::Broadcast, ())
            .await
            .is_err()
    );
    released(&scope, &retained).await;
    fiber.dispose().await.unwrap();
}
