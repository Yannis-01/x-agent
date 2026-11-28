use cordis_rs::{
    CallbackError, DispatchError, Event, EventRouting, Listener, ListenerOptions, PluginRunContext,
    PreparedPlugin, Runtime, sdk::FunctionPlugin,
};
use std::{
    convert::Infallible,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use tokio::sync::{Notify, mpsc};

struct Changed;
impl Event for Changed {
    const NAME: &'static str = "parallel.changed";
    type Args = ();
    type Output = ();
}
async fn scope(runtime: &Runtime) -> (cordis_rs::FiberHandle, PluginRunContext) {
    let saved = Arc::new(Mutex::new(None));
    let out = saved.clone();
    let owner = runtime
        .context()
        .spawn(
            PreparedPlugin::prepare(
                FunctionPlugin::new(
                    "parallel-owner",
                    move |ctx: PluginRunContext, _: Arc<()>| {
                        *out.lock().unwrap() = Some(ctx);
                        async { Ok::<_, Infallible>(()) }
                    },
                ),
                (),
            )
            .unwrap(),
        )
        .await
        .unwrap();
    let ctx = saved.lock().unwrap().take().unwrap();
    (owner, ctx)
}

#[tokio::test]
async fn parallel_starts_all_branches_and_waits_for_every_result_before_reporting_errors() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let (owner, ctx) = scope(&runtime).await;
    let gate = Arc::new(Notify::new());
    let (started, mut receive) = mpsc::unbounded_channel();
    ctx.listen::<Changed>(
        ListenerOptions::global(),
        Listener::observer_sync(|_, ()| Err(CallbackError::new("sync failure"))),
    )
    .unwrap();
    for (id, fail) in [(1, true), (2, false)] {
        let gate = gate.clone();
        let started = started.clone();
        ctx.listen::<Changed>(
            ListenerOptions::global(),
            Listener::observer(move |_, ()| {
                let gate = gate.clone();
                let started = started.clone();
                async move {
                    started.send(id).unwrap();
                    gate.notified().await;
                    if fail {
                        Err(CallbackError::new("async failure"))
                    } else {
                        Ok(())
                    }
                }
            }),
        )
        .unwrap();
    }
    ctx.listen::<Changed>(
        ListenerOptions::global(),
        Listener::observer_sync(|_, ()| panic!("contained panic")),
    )
    .unwrap();
    let root = runtime.context();
    let dispatch = tokio::spawn(async move {
        root.emit_parallel::<Changed>(EventRouting::Broadcast, ())
            .await
    });
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(3), receive.recv())
            .await
            .unwrap(),
        Some(1)
    );
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(3), receive.recv())
            .await
            .unwrap(),
        Some(2)
    );
    assert!(!dispatch.is_finished());
    gate.notify_waiters();
    let Err(DispatchError::Callbacks(errors)) = dispatch.await.unwrap() else {
        panic!("expected aggregate error")
    };
    assert_eq!(errors.len(), 3);
    assert!(
        errors
            .windows(2)
            .all(|w| w[0].registration < w[1].registration)
    );
    owner.dispose().await.unwrap();
}

#[tokio::test]
async fn parallel_keeps_inflight_callbacks_until_cleanup_and_never_replays_once_or_retired_snapshots()
 {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let (owner, ctx) = scope(&runtime).await;
    let started = Arc::new(Notify::new());
    let gate = Arc::new(Notify::new());
    let cleaned = Arc::new(AtomicBool::new(false));
    let clean = cleaned.clone();
    ctx.defer_sync("parallel resource", move || {
        clean.store(true, Ordering::SeqCst);
        Ok::<_, Infallible>(())
    })
    .unwrap();
    let signal = started.clone();
    let release = gate.clone();
    ctx.listen::<Changed>(
        ListenerOptions::global().once(),
        Listener::observer(move |_, ()| {
            let signal = signal.clone();
            let release = release.clone();
            async move {
                signal.notify_one();
                release.notified().await;
                Ok(())
            }
        }),
    )
    .unwrap();
    let stale = runtime
        .context()
        .select::<Changed>(EventRouting::Broadcast)
        .unwrap();
    let root = runtime.context();
    let dispatch = tokio::spawn(async move {
        root.emit_parallel::<Changed>(EventRouting::Broadcast, ())
            .await
    });
    started.notified().await;
    let retiring = tokio::spawn(async move { owner.dispose().await });
    tokio::task::yield_now().await;
    assert!(!cleaned.load(Ordering::SeqCst));
    assert!(!retiring.is_finished());
    stale.emit_parallel(()).await.unwrap();
    gate.notify_one();
    dispatch.await.unwrap().unwrap();
    retiring.await.unwrap().unwrap();
    assert!(cleaned.load(Ordering::SeqCst));
    runtime
        .context()
        .emit_parallel::<Changed>(EventRouting::Broadcast, ())
        .await
        .unwrap();
}
