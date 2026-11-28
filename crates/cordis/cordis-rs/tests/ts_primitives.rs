use cordis_rs::{
    CallbackError, Context, DispatchError, DispatchMode, Event, EventRouting, FiberState,
    InjectSpec, Listener, ListenerOptions, PluginRunContext, Runtime, Service, sdk::FunctionPlugin,
};
use std::{
    convert::Infallible,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
};
use tokio::sync::Notify;

struct Number;
impl Event for Number {
    const NAME: &'static str = "ts.number";
    type Args = i32;
    type Output = i32;
}
struct Notice;
impl Event for Notice {
    const NAME: &'static str = "ts.notice";
    type Args = i32;
    type Output = ();
}
struct Flag;
impl Event for Flag {
    const NAME: &'static str = "ts.flag";
    type Args = ();
    type Output = bool;
}
struct Text;
impl Event for Text {
    const NAME: &'static str = "ts.text";
    type Args = ();
    type Output = String;
}
struct Source;
impl Service for Source {
    const NAME: &'static str = "ts.source";
}

async fn owner(root: &Context) -> (cordis_rs::FiberHandle, PluginRunContext) {
    let saved = Arc::new(Mutex::new(None));
    let out = saved.clone();
    let fiber = root
        .plugin(
            FunctionPlugin::new("owner", move |ctx, _: Arc<()>| {
                *out.lock().unwrap() = Some(ctx);
                async { Ok::<_, Infallible>(()) }
            }),
            (),
        )
        .await
        .unwrap();
    let ctx = saved.lock().unwrap().take().unwrap();
    (fiber, ctx)
}

#[tokio::test]
async fn one_sync_listener_supports_all_five_modes_and_middleware_uses_on() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let (fiber, ctx) = owner(&root).await;
    let values = Arc::new(Mutex::new(Vec::new()));
    let out = values.clone();
    ctx.on::<Number>(
        ListenerOptions::global(),
        Listener::sync(move |_, n| {
            out.lock().unwrap().push(n);
            Ok(n * 2)
        }),
    )
    .unwrap();
    root.emit::<Number>(EventRouting::Broadcast, 1).unwrap();
    root.parallel::<Number>(EventRouting::Broadcast, 2)
        .await
        .unwrap();
    assert_eq!(
        root.serial::<Number>(EventRouting::Broadcast, 3)
            .await
            .unwrap(),
        Some(6)
    );
    assert_eq!(
        root.bail::<Number>(EventRouting::Broadcast, 4)
            .unwrap()
            .into_value()
            .unwrap(),
        Some(8)
    );
    assert_eq!(
        root.waterfall::<Number, _, _>(EventRouting::Broadcast, 5, |_| async { Ok(999) })
            .await
            .unwrap(),
        10
    );
    assert_eq!(*values.lock().unwrap(), [1, 2, 3, 4, 5]);
    ctx.on::<Number>(
        ListenerOptions::global().prepend(),
        Listener::around(|_, n, next| Box::pin(async move { Ok(next.run(n + 1).await? + 10) })),
    )
    .unwrap();
    assert_eq!(
        root.waterfall::<Number, _, _>(EventRouting::Broadcast, 1, |_| async { Ok(999) })
            .await
            .unwrap(),
        14
    );
    assert!(matches!(
        root.emit::<Number>(EventRouting::Broadcast, 0),
        Err(DispatchError::UnsupportedListener { .. })
    ));
    fiber.dispose().await.unwrap();
}

#[tokio::test]
async fn async_prefixes_start_now_and_bail_returns_the_first_promise() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let (fiber, ctx) = owner(&root).await;
    let gate = Arc::new(Notify::new());
    let values = Arc::new(Mutex::new(Vec::new()));
    let (out, wait) = (values.clone(), gate.clone());
    ctx.on::<Number>(
        ListenerOptions::global(),
        Listener::new(move |_, n| {
            let (out, wait) = (out.clone(), wait.clone());
            async move {
                out.lock().unwrap().push(n);
                wait.notified().await;
                out.lock().unwrap().push(n + 10);
                Ok(n)
            }
        }),
    )
    .unwrap();
    root.emit::<Number>(EventRouting::Broadcast, 1).unwrap();
    assert_eq!(*values.lock().unwrap(), [1]);
    let promise = root.bail::<Number>(EventRouting::Broadcast, 2).unwrap();
    assert!(promise.is_promise());
    assert_eq!(*values.lock().unwrap(), [1, 2]);
    gate.notify_waiters();
    assert_eq!(promise.await.unwrap(), Some(2));
    fiber.retire().await.unwrap();
    assert_eq!(*values.lock().unwrap(), [1, 2, 11, 12]);
}

#[tokio::test]
async fn false_continues_but_zero_and_empty_strings_bail() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let (fiber, ctx) = owner(&root).await;
    for value in [false, true] {
        ctx.on::<Flag>(
            ListenerOptions::global(),
            Listener::sync(move |_, ()| Ok(value)),
        )
        .unwrap();
    }
    for value in [0, 1] {
        ctx.on::<Number>(
            ListenerOptions::global(),
            Listener::sync(move |_, _| Ok(value)),
        )
        .unwrap();
    }
    ctx.on::<Text>(
        ListenerOptions::global(),
        Listener::sync(|_, ()| Ok(String::new())),
    )
    .unwrap();
    assert_eq!(
        root.bail::<Flag>(EventRouting::Broadcast, ())
            .unwrap()
            .into_value()
            .unwrap(),
        Some(true)
    );
    assert_eq!(
        root.serial::<Flag>(EventRouting::Broadcast, ())
            .await
            .unwrap(),
        Some(true)
    );
    assert_eq!(
        root.bail::<Number>(EventRouting::Broadcast, 0)
            .unwrap()
            .into_value()
            .unwrap(),
        Some(0)
    );
    assert_eq!(
        root.serial::<Text>(EventRouting::Broadcast, ())
            .await
            .unwrap(),
        Some(String::new())
    );
    fiber.dispose().await.unwrap();
}

#[tokio::test]
async fn dispatch_binds_after_checks_and_keeps_captured_once_without_public_admission_handles() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let (fiber, ctx) = owner(&root).await;
    let values = Arc::new(Mutex::new(Vec::new()));
    let (target, out) = (ctx.clone(), values.clone());
    let checks = Arc::new(AtomicUsize::new(0));
    let checked = checks.clone();
    ctx.on_dispatch::<Notice, _>(ListenerOptions::global(), move |request| {
        if checked.fetch_add(1, Ordering::SeqCst) == 0 {
            let out = out.clone();
            target
                .once::<Notice>(
                    ListenerOptions::global(),
                    Listener::sync(move |_, n| {
                        out.lock().unwrap().push(n);
                        Ok(())
                    }),
                )
                .unwrap();
        }
        let args = *request.args() * 2;
        Ok(request.with_args(args))
    })
    .unwrap();
    let first = root
        .dispatch::<Notice>(EventRouting::Broadcast, 2, DispatchMode::Emit)
        .unwrap();
    let second = root
        .dispatch::<Notice>(EventRouting::Broadcast, 3, DispatchMode::Emit)
        .unwrap();
    assert_eq!(first.len(), 1);
    assert!(values.lock().unwrap().is_empty());
    first.emit().unwrap();
    second.emit().unwrap();
    assert_eq!(*values.lock().unwrap(), [4, 6]);
    assert_eq!(checks.load(Ordering::SeqCst), 2);
    root.emit::<Notice>(EventRouting::Broadcast, 4).unwrap();
    assert_eq!(*values.lock().unwrap(), [4, 6]);
    fiber.dispose().await.unwrap();
}

#[tokio::test]
async fn emit_fails_fast_parallel_attempts_all_and_containment_belongs_to_notification_helper() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let (fiber, ctx) = owner(&root).await;
    let calls = Arc::new(AtomicUsize::new(0));
    ctx.on::<Notice>(
        ListenerOptions::global(),
        Listener::sync(|_, _| Err(CallbackError::new("first"))),
    )
    .unwrap();
    let out = calls.clone();
    ctx.on::<Notice>(
        ListenerOptions::global(),
        Listener::sync(move |_, _| {
            out.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }),
    )
    .unwrap();
    assert!(root.emit::<Notice>(EventRouting::Broadcast, 0).is_err());
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert!(
        root.parallel::<Notice>(EventRouting::Broadcast, 0)
            .await
            .is_err()
    );
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    let failures = Arc::new(AtomicUsize::new(0));
    let out = failures.clone();
    root.dispatch::<Notice>(EventRouting::Broadcast, 0, DispatchMode::Emit)
        .unwrap()
        .emit_contained(move |_| {
            out.fetch_add(1, Ordering::SeqCst);
        })
        .unwrap();
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    assert_eq!(failures.load(Ordering::SeqCst), 1);
    fiber.dispose().await.unwrap();
}

#[tokio::test]
async fn effect_runs_setup_now_and_composes_returned_resource_disposers() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let (fiber, ctx) = owner(&root).await;
    let calls = Arc::new(AtomicUsize::new(0));
    let trace = Arc::new(Mutex::new(Vec::new()));
    let (out, cleanup) = (calls.clone(), trace.clone());
    let group = ctx
        .effect("effect", move |nested| {
            let publication = nested.provide(Arc::new(Source)).unwrap();
            let listener = nested
                .on::<Notice>(
                    ListenerOptions::global(),
                    Listener::sync(move |_, _| {
                        out.fetch_add(1, Ordering::SeqCst);
                        Ok(())
                    }),
                )
                .unwrap();
            let task = nested.spawn_task(std::future::pending::<()>()).unwrap();
            let child = cleanup.clone();
            let inner = nested
                .defer_sync("nested", move || {
                    child.lock().unwrap().push("nested");
                    Ok::<_, Infallible>(())
                })
                .unwrap();
            cleanup.lock().unwrap().push("setup");
            Ok::<_, Infallible>(move || async move {
                cleanup.lock().unwrap().push("returned");
                listener.dispose().await.unwrap();
                publication.remove().await.unwrap();
                task.dispose().await.unwrap();
                inner.dispose().await.unwrap();
                Ok::<_, Infallible>(())
            })
        })
        .unwrap();
    assert_eq!(*trace.lock().unwrap(), ["setup"]);
    root.emit::<Notice>(EventRouting::Broadcast, 0).unwrap();
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert!(ctx.get::<Source>().is_ok());
    group.close().await.unwrap();
    assert_eq!(*trace.lock().unwrap(), ["setup", "returned", "nested"]);
    assert!(ctx.get::<Source>().is_err());
    root.emit::<Notice>(EventRouting::Broadcast, 0).unwrap();
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    fiber.dispose().await.unwrap();
}

#[tokio::test]
async fn failed_async_effect_cleans_partial_resources_and_plugin_ready_rejects_startup_error() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let (fiber, ctx) = owner(&root).await;
    let clean = Arc::new(Notify::new());
    let out = clean.clone();
    let result = ctx
        .effect_async("failed", move |nested| async move {
            let partial = nested
                .defer_sync("partial", move || {
                    out.notify_one();
                    Ok::<_, Infallible>(())
                })
                .map_err(CallbackError::with_source)?;
            partial.request_dispose();
            if true {
                return Err(CallbackError::new("setup"));
            }
            Ok::<_, CallbackError>(|| async { Ok::<_, Infallible>(()) })
        })
        .await;
    assert!(result.is_err());
    tokio::time::timeout(std::time::Duration::from_secs(2), clean.notified())
        .await
        .unwrap();
    let failed = ctx
        .plugin(
            FunctionPlugin::new("failed-child", |_, _: Arc<()>| async {
                Err::<(), _>(CallbackError::new("startup"))
            }),
            (),
        )
        .await;
    assert!(matches!(
        failed,
        Err(cordis_rs::sdk::PluginError::Lifecycle(
            cordis_rs::LifecycleError::ActivationFailed(_)
        ))
    ));
    let pending = ctx
        .inject(
            "consumer",
            InjectSpec::none().require::<Source>(),
            |_| async { Ok::<_, Infallible>(()) },
        )
        .await
        .unwrap();
    assert_eq!(pending.state().state, FiberState::Pending);
    fiber.dispose().await.unwrap();
    assert_eq!(pending.state().state, FiberState::Disposed);
}

#[tokio::test]
async fn asynchronous_effect_starts_at_call_and_disposal_joins_unfinished_setup() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let (fiber, ctx) = owner(&root).await;
    let trace = Arc::new(Mutex::new(Vec::new()));
    let gate = Arc::new(Notify::new());
    let (out, wait) = (trace.clone(), gate.clone());
    let initialized = ctx.effect_async("async", move |_| async move {
        out.lock().unwrap().push("prefix");
        wait.notified().await;
        out.lock().unwrap().push("setup");
        Ok::<_, Infallible>(move || async move {
            out.lock().unwrap().push("cleanup");
            Ok::<_, Infallible>(())
        })
    });
    assert_eq!(*trace.lock().unwrap(), ["prefix"]);
    fiber.request_retire();
    let retiring = tokio::spawn(async move { fiber.retire().await.unwrap() });
    tokio::task::yield_now().await;
    assert!(!retiring.is_finished());
    gate.notify_one();
    let group = initialized.await.unwrap();
    group.close().await.unwrap();
    retiring.await.unwrap();
    assert_eq!(*trace.lock().unwrap(), ["prefix", "setup", "cleanup"]);
}

#[tokio::test]
async fn derived_contexts_preserve_owner_and_reference_identity_without_live_authority() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    assert_eq!(root.view().id(), runtime.context().view().id());
    let (fiber, ctx) = owner(&root).await;
    let parent = ctx.view();
    let child = ctx.extend(7_u32).with_base_url("file:///plugins/");
    let view = child.view();
    assert_ne!(view.id(), parent.id());
    assert_eq!(view.owner(), Some(fiber.id()));
    assert_eq!(view.base_url(), Some("file:///plugins/"));
    assert_eq!(view.depth(), parent.depth() + 2);
    assert_eq!(view.parent().unwrap().parent().unwrap().id(), parent.id());
    fiber.dispose().await.unwrap();
    drop(child);
    drop(ctx);
    drop(root);
    drop(runtime);
    assert_eq!(view.owner(), Some(fiber.id()));
    assert_eq!(view.base_url(), Some("file:///plugins/"));
}

#[tokio::test]
async fn serial_rejects_a_lifecycle_wait_on_a_later_captured_callback_instead_of_hanging() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let (first, a) = owner(&root).await;
    let (second, b) = owner(&root).await;
    let target = second.clone();
    a.on::<Number>(
        ListenerOptions::global(),
        Listener::new(move |_, _| {
            let target = target.clone();
            async move {
                assert!(matches!(
                    target.dispose().await,
                    Err(cordis_rs::LifecycleError::RecursiveWait)
                ));
                Ok(1)
            }
        }),
    )
    .unwrap();
    b.on::<Number>(ListenerOptions::global(), Listener::sync(|_, _| Ok(2)))
        .unwrap();
    let answer = tokio::time::timeout(
        std::time::Duration::from_secs(2),
        root.serial::<Number>(EventRouting::Broadcast, 0),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(answer, Some(1));
    first.dispose().await.unwrap();
    second.dispose().await.unwrap();
}

#[tokio::test]
async fn calls_start_before_await_and_dropping_the_wait_preserves_started_work() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let (fiber, ctx) = owner(&root).await;
    let trace = Arc::new(Mutex::new(Vec::new()));
    for n in [1, 2] {
        let out = trace.clone();
        ctx.on::<Flag>(
            ListenerOptions::global(),
            Listener::sync(move |_, _| {
                out.lock().unwrap().push(n);
                Ok(false)
            }),
        )
        .unwrap();
    }
    let serial = root.serial::<Flag>(EventRouting::Broadcast, ());
    assert_eq!(*trace.lock().unwrap(), [1]);
    trace.lock().unwrap().push(0);
    assert_eq!(serial.await.unwrap(), None);
    assert_eq!(*trace.lock().unwrap(), [1, 0, 2]);
    trace.lock().unwrap().clear();
    let parallel = root.parallel::<Flag>(EventRouting::Broadcast, ());
    assert_eq!(*trace.lock().unwrap(), [1, 2]);
    parallel.await.unwrap();
    let release = Arc::new(Notify::new());
    let completed = Arc::new(Notify::new());
    let out = trace.clone();
    let (gate, done) = (release.clone(), completed.clone());
    ctx.on::<Number>(
        ListenerOptions::global(),
        Listener::new(move |_, n| {
            out.lock().unwrap().push(n);
            let (gate, done) = (gate.clone(), done.clone());
            async move {
                gate.notified().await;
                done.notify_one();
                Ok(n)
            }
        }),
    )
    .unwrap();
    let call = root.parallel::<Number>(EventRouting::Broadcast, 7);
    assert_eq!(*trace.lock().unwrap(), [1, 2, 7]);
    drop(call);
    release.notify_one();
    tokio::time::timeout(std::time::Duration::from_secs(2), completed.notified())
        .await
        .unwrap();
    let call = root.waterfall::<Number, _, _>(EventRouting::Broadcast, 8, |_| async { Ok(0) });
    assert_eq!(*trace.lock().unwrap(), [1, 2, 7, 8]);
    release.notify_one();
    assert_eq!(call.await.unwrap(), 8);
    let installed = Arc::new(Notify::new());
    let out = installed.clone();
    drop(root.plugin(
        FunctionPlugin::new("unawaited", move |_, _: Arc<()>| {
            out.notify_one();
            async { Ok::<_, Infallible>(()) }
        }),
        (),
    ));
    tokio::time::timeout(std::time::Duration::from_secs(2), installed.notified())
        .await
        .unwrap();
    fiber.dispose().await.unwrap();
}

#[tokio::test]
async fn cancelling_an_effect_wait_does_not_dispose_its_successful_setup() {
    use futures_util::FutureExt;
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let (fiber, ctx) = owner(&root).await;
    let gate = Arc::new(Notify::new());
    let done = Arc::new(Notify::new());
    let cleaned = Arc::new(AtomicUsize::new(0));
    let (wait, ready, count) = (gate.clone(), done.clone(), cleaned.clone());
    let call = ctx.effect_async("abandoned wait", move |_| async move {
        wait.notified().await;
        ready.notify_one();
        Ok::<_, Infallible>(move || async move {
            count.fetch_add(1, Ordering::SeqCst);
            Ok::<_, Infallible>(())
        })
    });
    assert!(call.now_or_never().is_none());
    assert!(
        fiber
            .get_effects()
            .iter()
            .any(|effect| effect.label.as_ref() == "abandoned wait")
    );
    gate.notify_one();
    done.notified().await;
    tokio::task::yield_now().await;
    assert_eq!(cleaned.load(Ordering::SeqCst), 0);
    fiber.dispose().await.unwrap();
    assert_eq!(cleaned.load(Ordering::SeqCst), 1);
}
