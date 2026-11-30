//! Reproductions for defects and TS-semantic counterexamples in MR !13 review.
use cordis_rs::{
    sdk::{Effect, FunctionPlugin},
    *,
};
use std::{
    convert::Infallible,
    future::Future,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

async fn bounded<T>(future: impl Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(3), future)
        .await
        .expect("review regression timed out")
}
async fn owner(root: &Context) -> (FiberHandle, PluginRunContext) {
    let saved = Arc::new(Mutex::new(None));
    let output = saved.clone();
    let fiber = bounded(root.plugin(
        FunctionPlugin::new("review-owner", move |ctx, _: Arc<()>| {
            *output.lock().unwrap() = Some(ctx);
            async { Ok::<_, Infallible>(()) }
        }),
        (),
    ))
    .await
    .unwrap();
    let scope = saved.lock().unwrap().take().unwrap();
    (fiber, scope)
}
struct Notice;
impl Event for Notice {
    const NAME: &'static str = "review.notice";
    type Args = usize;
    type Output = usize;
}

#[tokio::test]
async fn unbound_preparation_cannot_bypass_checks_with_new_arguments_or_mode() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let (fiber, ctx) = owner(&root).await;
    ctx.on_dispatch::<Notice, _>(ListenerOptions::global(), |request| {
        if *request.args() == 9 || request.mode() != DispatchMode::Emit {
            Err(CallbackError::new("denied request"))
        } else {
            Ok(request)
        }
    })
    .unwrap();
    let (snapshot, _) = root
        .prepare_dispatch::<Notice>(EventRouting::Broadcast, 1, DispatchMode::Emit)
        .unwrap();
    assert!(snapshot.clone().emit_now(9, |_| {}).is_err());
    assert!(snapshot.query_sync_with(1, |_| true).is_err());
    bounded(fiber.dispose()).await.unwrap();
}

#[tokio::test]
async fn native_immediate_notifications_execute_ordinary_callback_roles() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let (fiber, ctx) = owner(&root).await;
    let calls = Arc::new(AtomicUsize::new(0));
    let output = calls.clone();
    ctx.on(Listener::<Notice>::sync(move |_, _| {
        output.fetch_add(1, Ordering::SeqCst);
        Ok(10)
    }))
    .unwrap();
    let output = calls.clone();
    ctx.on(Listener::<Notice>::new(move |_, _| {
        let output = output.clone();
        async move {
            output.fetch_add(1, Ordering::SeqCst);
            Ok(20)
        }
    }))
    .unwrap();
    let (snapshot, args) = root
        .prepare_dispatch::<Notice>(EventRouting::Broadcast, 1, DispatchMode::Emit)
        .unwrap();
    snapshot
        .emit_now(args, |_| panic!("unexpected callback failure"))
        .unwrap();
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    bounded(fiber.dispose()).await.unwrap();
}

#[tokio::test]
async fn stopping_during_failed_apply_cleanup_preserves_generation_errors() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let (send, receive) = tokio::sync::oneshot::channel();
    let sender = Mutex::new(Some(send));
    let entered = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    let cleanup_entered = entered.clone();
    let cleanup_release = release.clone();
    let plugin = FunctionPlugin::new(
        "review-failing-cleanup",
        move |ctx: PluginRunContext, _: Arc<()>| {
            sender
                .lock()
                .unwrap()
                .take()
                .unwrap()
                .send(ctx.fiber().unwrap())
                .unwrap();
            let entered = cleanup_entered.clone();
            let release = cleanup_release.clone();
            ctx.defer("review-generation-error", move || async move {
                entered.notify_one();
                release.notified().await;
                Err::<(), _>(std::io::Error::other("generation cleanup failed"))
            })
            .unwrap();
            async { Err::<(), _>(std::io::Error::other("apply failed")) }
        },
    );
    let installation = tokio::spawn(async move {
        root.spawn(PreparedPlugin::prepare(plugin, ()).unwrap())
            .await
    });
    let fiber = bounded(receive).await.unwrap();
    bounded(entered.notified()).await;
    fiber.request_dispose();
    release.notify_one();
    let report = bounded(fiber.dispose()).await.unwrap();
    assert_eq!(report.cleanup_failures.len(), 1);
    assert_eq!(
        report.cleanup_failures[0].label(),
        "review-generation-error"
    );
    let _ = bounded(installation).await.unwrap();
}

#[tokio::test]
async fn failed_effect_does_not_collect_unreturned_independent_cleanups() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let (fiber, ctx) = owner(&runtime.context()).await;
    let calls = Arc::new(AtomicUsize::new(0));
    let output = calls.clone();
    let result = ctx.effect(move |ctx| {
        ctx.defer_sync("independent", move || {
            output.fetch_add(1, Ordering::SeqCst);
            Ok::<_, Infallible>(())
        })
        .unwrap();
        Err::<Effect, _>(std::io::Error::other("setup failed"))
    });
    assert!(result.is_err());
    assert_eq!(calls.load(Ordering::SeqCst), 0); // Fixed TS 4.0.5 has the same ownership.
    bounded(fiber.dispose()).await.unwrap();
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn ordinary_installation_announces_each_listener_registration_once() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let hub = runtime.observations();
    let (send, mut receive) = tokio::sync::mpsc::unbounded_channel();
    let subscription = hub.subscribe(ObservationFilter::default(), move |record| {
        send.send(record).unwrap();
        async { Ok::<_, ObservationCallbackError>(()) }
    });
    hub.log(LogLevel::Info, "review-fence", "start");
    let start = loop {
        let record = bounded(receive.recv()).await.unwrap();
        if matches!(&record.kind, ObservationKind::Log { message, .. } if &**message == "start") {
            break record.sequence;
        }
    };
    let fiber = bounded(runtime.context().plugin(
        FunctionPlugin::new(
            "review-observed-listener",
            |ctx: PluginRunContext, _: Arc<()>| {
                ctx.on(Listener::<Notice>::sync(|_, value| Ok(value)))
                    .unwrap();
                async { Ok::<_, Infallible>(()) }
            },
        ),
        (),
    ))
    .await
    .unwrap();
    bounded(fiber.dispose()).await.unwrap();
    hub.log(LogLevel::Info, "review-fence", "end");
    let mut end = None;
    let mut records = std::collections::BTreeMap::new();
    bounded(async {
        loop {
            let record = receive.recv().await.unwrap();
            if matches!(&record.kind, ObservationKind::Log { message, .. } if &**message == "end") {
                end = Some(record.sequence);
            }
            records.insert(record.sequence, record);
            if end.is_some_and(|end| {
                (start + 1..=end).all(|sequence| records.contains_key(&sequence))
            }) {
                break;
            }
        }
    })
    .await;
    let registration: Vec<_> = records
        .values()
        .filter_map(|record| match &record.kind {
            ObservationKind::ListenerRegistration { event, registered }
                if &**event == Notice::NAME =>
            {
                Some(*registered)
            }
            _ => None,
        })
        .collect();
    assert_eq!(registration, [true, false]);
    subscription.unsubscribe();
}
