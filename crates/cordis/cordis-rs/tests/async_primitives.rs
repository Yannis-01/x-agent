use cordis_rs::{
    BailResult, Context, Event, EventNext, EventRouting, Listener, ListenerOptions,
    PluginRunContext, Runtime, sdk::FunctionPlugin,
};
use std::{
    convert::Infallible,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
use tokio::sync::Notify;

struct Flag;
impl Event for Flag {
    const NAME: &'static str = "async.flag";
    type Args = ();
    type Output = bool;
}
struct Chain;
impl Event for Chain {
    const NAME: &'static str = "async.chain";
    type Args = i32;
    type Output = i32;
}
struct Notice;
impl Event for Notice {
    const NAME: &'static str = "async.notice";
    type Args = ();
    type Output = ();
}
struct Step;
impl Event for Step {
    const NAME: &'static str = "async.step";
    type Args = &'static str;
    type Output = ();
}

async fn owner(ctx: &Context) -> (cordis_rs::FiberHandle, PluginRunContext) {
    let saved = Arc::new(Mutex::new(None));
    let out = saved.clone();
    let fiber = ctx
        .plugin(
            FunctionPlugin::new("async owner", move |ctx, _: Arc<()>| {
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
async fn asynchronous_bail_stops_on_the_promise_even_when_it_resolves_false() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let (fiber, ctx) = owner(&root).await;
    let hits = Arc::new(AtomicUsize::new(0));
    ctx.on::<Flag>(ListenerOptions::global(), Listener::sync(|_, _| Ok(false)))
        .unwrap();
    let out = hits.clone();
    ctx.once::<Flag>(
        ListenerOptions::global(),
        Listener::new(move |_, _| {
            out.fetch_add(1, Ordering::SeqCst);
            async { Ok(false) }
        }),
    )
    .unwrap();
    let out = hits.clone();
    ctx.on::<Flag>(
        ListenerOptions::global(),
        Listener::sync(move |_, _| {
            out.fetch_add(10, Ordering::SeqCst);
            Ok(true)
        }),
    )
    .unwrap();
    let result = root.bail::<Flag>(EventRouting::Broadcast, ()).unwrap();
    assert!(result.is_promise());
    assert_eq!(hits.load(Ordering::SeqCst), 1);
    assert_eq!(result.await.unwrap(), Some(false));
    assert_eq!(hits.load(Ordering::SeqCst), 1);
    assert_eq!(
        root.bail::<Flag>(EventRouting::Broadcast, ())
            .unwrap()
            .into_value()
            .unwrap(),
        Some(true)
    );
    fiber.dispose().await.unwrap();
}

#[tokio::test]
async fn bail_rejection_stays_asynchronous_and_an_abandoned_wait_still_drains() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let (fiber, ctx) = owner(&root).await;
    let gate = Arc::new(Notify::new());
    let ended = Arc::new(Notify::new());
    let (wait, done) = (gate.clone(), ended.clone());
    ctx.once::<Flag>(
        ListenerOptions::global(),
        Listener::new(move |_, _| {
            let (wait, done) = (wait.clone(), done.clone());
            async move {
                wait.notified().await;
                done.notify_one();
                Err(cordis_rs::CallbackError::new("rejected"))
            }
        }),
    )
    .unwrap();
    let result = root.bail::<Flag>(EventRouting::Broadcast, ()).unwrap();
    assert!(matches!(result, BailResult::Promise(_)));
    drop(result);
    fiber.request_retire();
    let closing = tokio::spawn(async move { fiber.retire().await.unwrap() });
    tokio::task::yield_now().await;
    assert!(!closing.is_finished());
    gate.notify_one();
    ended.notified().await;
    closing.await.unwrap();
    let (fiber, ctx) = owner(&root).await;
    ctx.on::<Flag>(
        ListenerOptions::global(),
        Listener::new(|_, _| async { Err(cordis_rs::CallbackError::new("reject now")) }),
    )
    .unwrap();
    let result = root.bail::<Flag>(EventRouting::Broadcast, ()).unwrap();
    assert!(result.is_promise());
    assert!(result.await.unwrap_err().to_string().contains("callbacks"));
    fiber.dispose().await.unwrap();
}

#[tokio::test]
async fn next_can_escape_its_callback_and_repeated_calls_share_the_remaining_cursor() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let (outer, a) = owner(&root).await;
    let (inner, b) = owner(&root).await;
    let saved = Arc::new(Mutex::new(None::<EventNext<Chain>>));
    let out = saved.clone();
    a.on::<Chain>(
        ListenerOptions::global(),
        Listener::around(move |_, _, next| {
            *out.lock().unwrap() = Some(next);
            Box::pin(async { Ok(7) })
        }),
    )
    .unwrap();
    b.once::<Chain>(ListenerOptions::global(), Listener::sync(|_, n| Ok(n + 1)))
        .unwrap();
    let tails = Arc::new(AtomicUsize::new(0));
    let out = tails.clone();
    assert_eq!(
        root.waterfall::<Chain, _, _>(EventRouting::Broadcast, 1, move |n| {
            out.fetch_add(1, Ordering::SeqCst);
            async move { Ok(n * 10) }
        })
        .await
        .unwrap(),
        7
    );
    // The saved continuation retains only the still-uncalled inner callback.
    tokio::time::timeout(Duration::from_secs(2), outer.retire())
        .await
        .unwrap()
        .unwrap();
    let next = saved.lock().unwrap().take().unwrap();
    let copy = next.clone();
    assert_eq!(next.run(2).await.unwrap(), 3);
    assert_eq!(copy.run(3).await.unwrap(), 30);
    assert_eq!(next.run(4).await.unwrap(), 40);
    assert_eq!(tails.load(Ordering::SeqCst), 2);
    drop(next);
    drop(copy);
    inner.dispose().await.unwrap();
}

#[tokio::test]
async fn unawaited_next_runs_its_prefix_now_and_tail_after_the_outer_owner_has_retired() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let (outer, a) = owner(&root).await;
    let (inner, b) = owner(&root).await;
    let trace = Arc::new(Mutex::new(Vec::new()));
    let gate = Arc::new(Notify::new());
    let done = Arc::new(Notify::new());
    let out = trace.clone();
    a.on::<Chain>(
        ListenerOptions::global(),
        Listener::around(move |_, n, next| {
            let out = out.clone();
            Box::pin(async move {
                drop(next.run(n));
                out.lock().unwrap().push("outer");
                Ok(7)
            })
        }),
    )
    .unwrap();
    let (out, wait, ended, parent) = (trace.clone(), gate.clone(), done.clone(), outer.clone());
    b.on::<Chain>(
        ListenerOptions::global(),
        Listener::new(move |_, n| {
            let (out, wait, ended, parent) =
                (out.clone(), wait.clone(), ended.clone(), parent.clone());
            async move {
                out.lock().unwrap().push("prefix");
                wait.notified().await;
                parent
                    .dispose()
                    .await
                    .map_err(cordis_rs::CallbackError::with_source)?;
                out.lock().unwrap().push("tail");
                ended.notify_one();
                Ok(n)
            }
        }),
    )
    .unwrap();
    assert_eq!(
        root.waterfall::<Chain, _, _>(EventRouting::Broadcast, 2, |_| async { Ok(0) })
            .await
            .unwrap(),
        7
    );
    assert_eq!(*trace.lock().unwrap(), ["prefix", "outer"]);
    outer.retire().await.unwrap();
    gate.notify_one();
    tokio::time::timeout(Duration::from_secs(2), done.notified())
        .await
        .unwrap();
    inner.retire().await.unwrap();
    assert_eq!(*trace.lock().unwrap(), ["prefix", "outer", "tail"]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn framework_ready_awaits_have_fifo_reaction_order_on_a_multithread_executor() {
    for _ in 0..20 {
        let runtime = Runtime::new(tokio::runtime::Handle::current());
        let root = runtime.context();
        let (fiber, ctx) = owner(&root).await;
        let trace = Arc::new(Mutex::new(Vec::new()));
        for suffix in ['1', '2'] {
            let out = trace.clone();
            ctx.on::<Step>(
                ListenerOptions::global(),
                Listener::sync(move |_, n| {
                    out.lock().unwrap().push(format!("{n}{suffix}"));
                    Ok(())
                }),
            )
            .unwrap();
        }
        let out = trace.clone();
        runtime
            .run(async move {
                let a = root.serial::<Step>(EventRouting::Broadcast, "a");
                let b = root.serial::<Step>(EventRouting::Broadcast, "b");
                out.lock().unwrap().push("caller".into());
                cordis_rs::sdk::await_future(a).await.unwrap();
                out.lock().unwrap().push("a done".into());
                let c = root.serial::<Step>(EventRouting::Broadcast, "c");
                b.await.unwrap();
                out.lock().unwrap().push("b done".into());
                c.await.unwrap();
                out.lock().unwrap().push("c done".into());
            })
            .await
            .unwrap();
        assert_eq!(
            *trace.lock().unwrap(),
            [
                "a1", "b1", "caller", "a2", "b2", "a done", "c1", "c2", "b done", "c done"
            ]
        );
        fiber.dispose().await.unwrap();
    }
}

#[tokio::test]
async fn ready_await_inside_an_opaque_user_future_needs_a_source_level_yield() {
    for explicit_yield in [false, true] {
        let runtime = Runtime::new(tokio::runtime::Handle::current());
        let root = runtime.context();
        let (fiber, ctx) = owner(&root).await;
        let trace = Arc::new(Mutex::new(Vec::new()));
        let done = Arc::new(Notify::new());
        let (out, ended) = (trace.clone(), done.clone());
        ctx.on::<Notice>(
            ListenerOptions::global(),
            Listener::new(move |_, _| {
                let (out, ended) = (out.clone(), ended.clone());
                async move {
                    out.lock().unwrap().push("before");
                    std::future::ready(()).await;
                    if explicit_yield {
                        cordis_rs::sdk::yield_now().await;
                    }
                    out.lock().unwrap().push("after");
                    ended.notify_one();
                    Ok(())
                }
            }),
        )
        .unwrap();
        let out = trace.clone();
        runtime
            .run(async move {
                root.emit::<Notice>(EventRouting::Broadcast, ()).unwrap();
                out.lock().unwrap().push("caller");
                done.notified().await;
            })
            .await
            .unwrap();
        let expected = if explicit_yield {
            vec!["before", "caller", "after"]
        } else {
            vec!["before", "after", "caller"]
        };
        assert_eq!(*trace.lock().unwrap(), expected);
        fiber.dispose().await.unwrap();
    }
}

#[tokio::test]
async fn a_panicking_host_job_does_not_stop_other_microtasks() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    assert!(runtime.run(async { panic!("host future") }).await.is_err());
    assert_eq!(runtime.run(async { 9 }).await.unwrap(), 9);
}

#[tokio::test]
async fn started_api_futures_outlive_the_context_and_labels_that_created_them() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let saved = Arc::new(Mutex::new(None));
    let out = saved.clone();
    let installation = runtime.context().plugin(
        FunctionPlugin::new("owned API owner", move |ctx, _: Arc<()>| {
            *out.lock().unwrap() = Some(ctx);
            async { Ok::<_, Infallible>(()) }
        }),
        (),
    );
    let fiber = tokio::spawn(installation).await.unwrap().unwrap();
    let ctx = saved.lock().unwrap().take().unwrap();
    let child = ctx.clone().plugin(
        FunctionPlugin::new("owned child", |_, _: Arc<()>| async {
            Ok::<_, Infallible>(())
        }),
        (),
    );
    let child = tokio::spawn(child).await.unwrap().unwrap();
    let injection = {
        let view = ctx.clone();
        let name = String::from("owned injection");
        view.inject(name.as_str(), cordis_rs::InjectSpec::none(), |_| async {
            Ok::<_, Infallible>(())
        })
    };
    let injected = tokio::spawn(injection).await.unwrap().unwrap();
    let closed = Arc::new(AtomicUsize::new(0));
    let out = closed.clone();
    let effect = {
        let view = ctx.clone();
        let label = String::from("owned setup");
        view.effect_async(label.as_str(), move |_| async move {
            Ok::<_, Infallible>(move || async move {
                out.fetch_add(1, Ordering::SeqCst);
                Ok::<_, Infallible>(())
            })
        })
    };
    let effect = tokio::spawn(effect).await.unwrap().unwrap();
    effect.close().await.unwrap();
    injected.dispose().await.unwrap();
    child.dispose().await.unwrap();
    fiber.dispose().await.unwrap();
    assert_eq!(closed.load(Ordering::SeqCst), 1);
}

struct ApplyPoll {
    waker: Mutex<Option<std::task::Waker>>,
    polls: AtomicUsize,
    first: Notify,
    entered: Notify,
    release: (Mutex<bool>, std::sync::Condvar),
    cleaned: Notify,
    dropped: Notify,
    trace: Mutex<Vec<&'static str>>,
}
struct HeldApply(Arc<ApplyPoll>);
impl std::future::Future for HeldApply {
    type Output = Result<(), Infallible>;
    fn poll(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Self::Output> {
        *self.0.waker.lock().unwrap() = Some(cx.waker().clone());
        if self.0.polls.fetch_add(1, Ordering::SeqCst) == 0 {
            self.0.first.notify_one();
        } else {
            self.0.entered.notify_one();
            let (lock, changed) = &self.0.release;
            let _ = changed
                .wait_timeout_while(lock.lock().unwrap(), Duration::from_secs(10), |released| {
                    !*released
                })
                .unwrap();
        }
        std::task::Poll::Pending
    }
}
impl Drop for HeldApply {
    fn drop(&mut self) {
        self.0.trace.lock().unwrap().push("apply dropped");
        self.0.dropped.notify_one();
    }
}
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn stopping_apply_waits_for_its_current_poll_before_resource_cleanup() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let shared = Arc::new(ApplyPoll {
        waker: Mutex::new(None),
        polls: AtomicUsize::new(0),
        first: Notify::new(),
        entered: Notify::new(),
        release: (Mutex::new(false), std::sync::Condvar::new()),
        cleaned: Notify::new(),
        dropped: Notify::new(),
        trace: Mutex::new(Vec::new()),
    });
    let out = shared.clone();
    let prepared = cordis_rs::PreparedPlugin::prepare(
        FunctionPlugin::new("polling apply", move |ctx, _: Arc<()>| {
            let cleaned = out.clone();
            ctx.defer_sync("resource", move || {
                cleaned.trace.lock().unwrap().push("resource cleaned");
                cleaned.cleaned.notify_one();
                Ok::<_, Infallible>(())
            })
            .unwrap();
            HeldApply(out.clone())
        }),
        (),
    )
    .unwrap();
    let root = runtime.context();
    let installing = tokio::spawn(async move { root.spawn(prepared).await });

    tokio::time::timeout(Duration::from_secs(10), shared.first.notified())
        .await
        .unwrap();

    let fiber = runtime
        .context()
        .registry()
        .fibers()
        .into_iter()
        .next()
        .unwrap();
    shared.waker.lock().unwrap().take().unwrap().wake();
    tokio::time::timeout(Duration::from_secs(10), shared.entered.notified())
        .await
        .unwrap();

    fiber.request_dispose();

    let closing = tokio::spawn(async move { fiber.dispose().await.unwrap() });
    let cleaned_while_polling =
        tokio::time::timeout(Duration::from_millis(100), shared.cleaned.notified())
            .await
            .is_ok();
    // Release before assertions so a failing test cannot strand a runtime worker.

    *shared.release.0.lock().unwrap() = true;
    shared.release.1.notify_all();
    tokio::time::timeout(Duration::from_secs(10), shared.dropped.notified())
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(10), closing)
        .await
        .unwrap()
        .unwrap();
    shared.waker.lock().unwrap().take();
    let _ = installing.await.unwrap();
    assert!(
        !cleaned_while_polling,
        "cleanup ran concurrently with apply's synchronous poll"
    );
    assert_eq!(
        *shared.trace.lock().unwrap(),
        ["apply dropped", "resource cleaned"]
    );
}

#[tokio::test]
async fn apply_self_stop_prevents_its_queued_continuation_from_running() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let late = Arc::new(AtomicUsize::new(0));
    let out = late.clone();
    let result = runtime
        .context()
        .plugin(
            FunctionPlugin::new("self stop", move |ctx, _: Arc<()>| {
                let out = out.clone();
                async move {
                    cordis_rs::sdk::yield_now().await;
                    ctx.fiber().unwrap().request_dispose();
                    cordis_rs::sdk::yield_now().await;
                    out.fetch_add(1, Ordering::SeqCst);
                    Ok::<_, Infallible>(())
                }
            }),
            (),
        )
        .await;
    assert!(result.is_err());
    assert_eq!(late.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn ready_await_adapter_preserves_fifo_with_competing_serial_work() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let (fiber, ctx) = owner(&root).await;
    let trace = Arc::new(Mutex::new(Vec::new()));
    let out = trace.clone();
    ctx.on::<Notice>(
        ListenerOptions::global(),
        Listener::new(move |_, _| {
            let out = out.clone();
            async move {
                out.lock().unwrap().push("before");
                cordis_rs::sdk::await_future(std::future::ready(())).await;
                out.lock().unwrap().push("after");
                Ok(())
            }
        }),
    )
    .unwrap();
    for text in ["s1", "s2"] {
        let out = trace.clone();
        ctx.on::<Step>(
            ListenerOptions::global(),
            Listener::sync(move |_, _| {
                out.lock().unwrap().push(text);
                Ok(())
            }),
        )
        .unwrap();
    }
    let out = trace.clone();
    runtime
        .run(async move {
            root.emit::<Notice>(EventRouting::Broadcast, ()).unwrap();
            let serial = root.serial::<Step>(EventRouting::Broadcast, "s");
            out.lock().unwrap().push("caller");
            serial.await.unwrap();
            out.lock().unwrap().push("serial done");
        })
        .await
        .unwrap();
    fiber.dispose().await.unwrap();
    assert_eq!(
        *trace.lock().unwrap(),
        ["before", "s1", "caller", "after", "s2", "serial done"]
    );
}
