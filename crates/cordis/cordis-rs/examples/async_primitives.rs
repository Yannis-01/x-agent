use cordis_rs::{
    Context, Event, EventNext, EventRouting, Listener, ListenerOptions, PluginRunContext, Runtime,
    sdk::FunctionPlugin,
};
use std::{
    convert::Infallible,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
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
struct Step;
impl Event for Step {
    const NAME: &'static str = "async.step";
    type Args = &'static str;
    type Output = ();
}
struct Notice;
impl Event for Notice {
    const NAME: &'static str = "async.notice";
    type Args = ();
    type Output = ();
}
async fn owner(root: &Context) -> (cordis_rs::FiberHandle, PluginRunContext) {
    let saved = Arc::new(Mutex::new(None));
    let out = saved.clone();
    let fiber = root
        .plugin(
            FunctionPlugin::new("oracle", move |ctx, _: Arc<()>| {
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
#[tokio::main(flavor = "multi_thread", worker_threads = 4)]
async fn main() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let (fiber, ctx) = owner(&root).await;
    let hits = Arc::new(Mutex::new(Vec::new()));
    ctx.on::<Flag>(ListenerOptions::global(), Listener::sync(|_, _| Ok(false)))
        .unwrap();
    let out = hits.clone();
    ctx.once::<Flag>(
        ListenerOptions::global(),
        Listener::new(move |_, _| {
            out.lock().unwrap().push("async");
            async { Ok(false) }
        }),
    )
    .unwrap();
    let out = hits.clone();
    ctx.on::<Flag>(
        ListenerOptions::global(),
        Listener::sync(move |_, _| {
            out.lock().unwrap().push("last");
            Ok(true)
        }),
    )
    .unwrap();
    let result = root.bail::<Flag>(EventRouting::Broadcast, ()).unwrap();
    let is_promise = result.is_promise();
    let prefix = hits.lock().unwrap().clone();
    let resolved = result.await.unwrap();
    let last = root
        .bail::<Flag>(EventRouting::Broadcast, ())
        .unwrap()
        .into_value()
        .unwrap();
    fiber.dispose().await.unwrap();
    let (fiber, ctx) = owner(&root).await;
    ctx.on::<Flag>(
        ListenerOptions::global(),
        Listener::new(|_, _| async { Err(cordis_rs::CallbackError::new("expected")) }),
    )
    .unwrap();
    let rejected = root.bail::<Flag>(EventRouting::Broadcast, ()).unwrap();
    let rejected_promise = rejected.is_promise();
    let error = match rejected.await.unwrap_err() {
        cordis_rs::DispatchError::Callbacks(mut failures) => failures.remove(0).error.to_string(),
        error => error.to_string(),
    };
    fiber.dispose().await.unwrap();
    let (fiber, ctx) = owner(&root).await;
    let saved = Arc::new(Mutex::new(None::<EventNext<Chain>>));
    let out = saved.clone();
    ctx.on::<Chain>(
        ListenerOptions::global(),
        Listener::around(move |_, _, next| {
            *out.lock().unwrap() = Some(next);
            Box::pin(async { Ok(7) })
        }),
    )
    .unwrap();
    ctx.once::<Chain>(ListenerOptions::global(), Listener::sync(|_, n| Ok(n + 1)))
        .unwrap();
    let tails = Arc::new(AtomicUsize::new(0));
    let out = tails.clone();
    let initial = root
        .waterfall::<Chain, _, _>(EventRouting::Broadcast, 1, move |_| {
            out.fetch_add(1, Ordering::SeqCst);
            async { Ok(10) }
        })
        .await
        .unwrap();
    let next = saved.lock().unwrap().take().unwrap();
    let cursor = [
        initial,
        next.run(1).await.unwrap(),
        next.run(1).await.unwrap(),
        next.run(1).await.unwrap(),
        tails.load(Ordering::SeqCst) as i32,
    ];
    drop(next);
    fiber.dispose().await.unwrap();
    let (fiber, ctx) = owner(&root).await;
    let trace = Arc::new(Mutex::new(Vec::new()));
    let gate = Arc::new(Notify::new());
    let done = Arc::new(Notify::new());
    let out = trace.clone();
    ctx.on::<Chain>(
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
    let (out, wait, ended) = (trace.clone(), gate.clone(), done.clone());
    ctx.on::<Chain>(
        ListenerOptions::global(),
        Listener::new(move |_, n| {
            let (out, wait, ended) = (out.clone(), wait.clone(), ended.clone());
            async move {
                out.lock().unwrap().push("prefix");
                wait.notified().await;
                out.lock().unwrap().push("tail");
                ended.notify_one();
                Ok(n)
            }
        }),
    )
    .unwrap();
    let short = root
        .waterfall::<Chain, _, _>(EventRouting::Broadcast, 2, |_| async { Ok(0) })
        .await
        .unwrap();
    let front = trace.lock().unwrap().clone();
    gate.notify_one();
    done.notified().await;
    fiber.dispose().await.unwrap();
    let (fiber, ctx) = owner(&root).await;
    let order = Arc::new(Mutex::new(Vec::new()));
    for suffix in ['1', '2'] {
        let out = order.clone();
        ctx.on::<Step>(
            ListenerOptions::global(),
            Listener::sync(move |_, n| {
                out.lock().unwrap().push(format!("{n}{suffix}"));
                Ok(())
            }),
        )
        .unwrap();
    }
    let (out, scope) = (order.clone(), root.clone());
    runtime
        .run(async move {
            let a = scope.serial::<Step>(EventRouting::Broadcast, "a");
            let b = scope.serial::<Step>(EventRouting::Broadcast, "b");
            out.lock().unwrap().push("caller".into());
            cordis_rs::sdk::await_future(a).await.unwrap();
            out.lock().unwrap().push("a done".into());
            let c = scope.serial::<Step>(EventRouting::Broadcast, "c");
            b.await.unwrap();
            out.lock().unwrap().push("b done".into());
            c.await.unwrap();
            out.lock().unwrap().push("c done".into());
        })
        .await
        .unwrap();
    let serial_order = order.lock().unwrap().clone();
    order.lock().unwrap().clear();
    let (out, scope) = (order.clone(), root.clone());
    runtime
        .run(async move {
            let a = scope.parallel::<Step>(EventRouting::Broadcast, "a");
            let b = scope.serial::<Step>(EventRouting::Broadcast, "b");
            out.lock().unwrap().push("caller".into());
            b.await.unwrap();
            out.lock().unwrap().push("b done".into());
            let c = scope.serial::<Step>(EventRouting::Broadcast, "c");
            a.await.unwrap();
            out.lock().unwrap().push("a done".into());
            c.await.unwrap();
            out.lock().unwrap().push("c done".into());
        })
        .await
        .unwrap();
    let parallel_order = order.lock().unwrap().clone();
    order.lock().unwrap().clear();
    ctx.on::<Flag>(ListenerOptions::global(), Listener::sync(|_, _| Ok(false)))
        .unwrap();
    let (out, scope) = (order.clone(), root.clone());
    runtime
        .run(async move {
            let serial = scope.serial::<Step>(EventRouting::Broadcast, "s");
            let value = scope.bail::<Flag>(EventRouting::Broadcast, ()).unwrap();
            out.lock().unwrap().push("caller".into());
            cordis_rs::sdk::await_future(value).await.unwrap();
            out.lock().unwrap().push("bail done".into());
            serial.await.unwrap();
            out.lock().unwrap().push("serial done".into());
        })
        .await
        .unwrap();
    let bail_order = order.lock().unwrap().clone();
    fiber.dispose().await.unwrap();
    let (fiber, ctx) = owner(&root).await;
    let ready = Arc::new(Mutex::new(Vec::new()));
    let done = Arc::new(Notify::new());
    let (out, ended) = (ready.clone(), done.clone());
    ctx.on::<Notice>(
        ListenerOptions::global(),
        Listener::new(move |_, _| {
            let (out, ended) = (out.clone(), ended.clone());
            async move {
                out.lock().unwrap().push("before");
                std::future::ready(()).await;
                cordis_rs::sdk::yield_now().await;
                out.lock().unwrap().push("after");
                ended.notify_one();
                Ok(())
            }
        }),
    )
    .unwrap();
    let (out, scope) = (ready.clone(), root.clone());
    runtime
        .run(async move {
            scope.emit::<Notice>(EventRouting::Broadcast, ()).unwrap();
            out.lock().unwrap().push("caller");
            done.notified().await;
        })
        .await
        .unwrap();
    fiber.dispose().await.unwrap();
    let (fiber, ctx) = owner(&root).await;
    let interleaved = Arc::new(Mutex::new(Vec::new()));
    let done = Arc::new(Notify::new());
    let (out, ended) = (interleaved.clone(), done.clone());
    ctx.on::<Notice>(
        ListenerOptions::global(),
        Listener::new(move |_, _| {
            let (out, ended) = (out.clone(), ended.clone());
            async move {
                out.lock().unwrap().push("before");
                cordis_rs::sdk::await_future(std::future::ready(())).await;
                out.lock().unwrap().push("after");
                ended.notify_one();
                Ok(())
            }
        }),
    )
    .unwrap();
    for text in ["s1", "s2"] {
        let out = interleaved.clone();
        ctx.on::<Step>(
            ListenerOptions::global(),
            Listener::sync(move |_, _| {
                out.lock().unwrap().push(text);
                Ok(())
            }),
        )
        .unwrap();
    }
    let (out, scope) = (interleaved.clone(), root.clone());
    runtime
        .run(async move {
            scope.emit::<Notice>(EventRouting::Broadcast, ()).unwrap();
            let serial = scope.serial::<Step>(EventRouting::Broadcast, "s");
            out.lock().unwrap().push("caller");
            serial.await.unwrap();
            out.lock().unwrap().push("serial done");
            done.notified().await;
        })
        .await
        .unwrap();
    fiber.dispose().await.unwrap();
    println!(
        "{}",
        serde_json::json!({
            "async_bail_promise":[is_promise,prefix,resolved,last,*hits.lock().unwrap()],
            "async_bail_rejection":[rejected_promise,[error]],"owned_next_saved_cursor":cursor,
            "owned_next_unawaited":[short,front,*trace.lock().unwrap()],"framework_microtask_fifo":serial_order, "framework_parallel_microtask_fifo":parallel_order, "bail_value_await_fifo":bail_order,"ready_await_workaround":*ready.lock().unwrap(),"ready_await_interleaving":*interleaved.lock().unwrap(),
        })
    );
}
