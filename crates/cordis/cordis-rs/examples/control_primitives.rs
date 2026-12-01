//! Fixed @deepseek-ai/cordis@4.0.5 effect and control-hook counterparts.
use cordis_rs::{
    sdk::{Effect, FunctionPlugin},
    *,
};
use serde_json::json;
use std::{
    convert::Infallible,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
};
async fn owner(root: &Context, inject: InjectSpec) -> (FiberHandle, PluginRunContext) {
    let saved = Arc::new(Mutex::new(None));
    let out = saved.clone();
    let fiber = root
        .plugin(
            FunctionPlugin::new("control", move |ctx, _: Arc<()>| {
                *out.lock().unwrap() = Some(ctx);
                async { Ok::<_, Infallible>(()) }
            })
            .inject(inject),
            (),
        )
        .await
        .unwrap();
    let ctx = saved.lock().unwrap().take().unwrap();
    (fiber, ctx)
}
struct Original;
struct Routed;
struct Wrapped;
struct Counter(usize);
impl Event for Original {
    const NAME: &'static str = "control.original";
    type Args = usize;
    type Output = ();
}
impl Event for Routed {
    const NAME: &'static str = "control.routed";
    type Args = usize;
    type Output = ();
}
impl Event for Wrapped {
    const NAME: &'static str = "control.wrapped";
    type Args = usize;
    type Output = usize;
}
impl Service for Counter {
    const NAME: &'static str = "counter";
}
#[tokio::main(flavor = "current_thread")]
async fn main() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let (owner_fiber, ctx) = owner(&root, InjectSpec::none()).await;
    let order = Arc::new(Mutex::new(Vec::new()));
    let output = order.clone();
    let effect = ctx
        .effect(move |_| {
            Ok::<_, Infallible>(Effect::iter((1..=3).map(move |n| {
                output.lock().unwrap().push(n);
                let output = output.clone();
                move || async move {
                    output.lock().unwrap().push(-n);
                    Ok::<_, Infallible>(())
                }
            })))
        })
        .unwrap();
    effect.close().await.unwrap();
    let rollback = Arc::new(Mutex::new(Vec::new()));
    let output = rollback.clone();
    let (failed_owner, failed_ctx) = owner(&root, InjectSpec::none()).await;
    let failed = failed_ctx
        .effect(move |_| {
            Ok::<_, Infallible>(Effect::try_iter((0..2).map(move |n| {
                if n == 1 {
                    return Err(std::io::Error::other("iterator failed"));
                }
                let output = output.clone();
                Ok(move || async move {
                    output.lock().unwrap().push(1);
                    Ok::<_, Infallible>(())
                })
            })))
        })
        .is_err();
    // Joining a failed effect's already-started rollback through owner teardown.
    failed_owner.dispose().await.unwrap();
    let streaming = Arc::new(Mutex::new(Vec::new()));
    let output = streaming.clone();
    let entered = Arc::new(tokio::sync::Notify::new());
    let begin = entered.clone();
    let (release, gate) = tokio::sync::oneshot::channel();
    let stream = ctx
        .effect(move |_| {
            Ok::<_, Infallible>(Effect::stream(futures_util::stream::unfold(
                Some(gate),
                move |state| {
                    let output = output.clone();
                    let begin = begin.clone();
                    async move {
                        let gate = state?;
                        output.lock().unwrap().push("next");
                        begin.notify_one();
                        gate.await.unwrap();
                        Some((
                            move || async move {
                                output.lock().unwrap().push("cleanup");
                                Ok::<_, Infallible>(())
                            },
                            None,
                        ))
                    }
                },
            )))
        })
        .unwrap();
    entered.notified().await;
    stream.request_close();
    release.send(()).unwrap();
    stream.close().await.unwrap();
    let redirected = Arc::new(Mutex::new(Vec::new()));
    let output = redirected.clone();
    ctx.on_any_listen(ListenerOptions::global(), move |request| {
        if !request.is_event::<Original>() {
            return Ok(request);
        }
        let output = output.clone();
        let stop = request
            .owner()
            .on::<Routed>(Listener::sync(move |_, n| {
                output.lock().unwrap().push(n + 10);
                Ok(())
            }))
            .unwrap();
        Ok(request.takeover(stop))
    })
    .unwrap();
    let stop = ctx
        .on::<Original>(Listener::sync(|_, _| panic!("replaced")))
        .unwrap();
    root.emit::<Original>(1).unwrap();
    root.emit::<Routed>(1).unwrap();
    stop.dispose().await.unwrap();
    root.emit::<Routed>(2).unwrap();
    ctx.on_any_listen(ListenerOptions::global(), |request| {
        if !request.is_event::<Wrapped>() {
            return Ok(request);
        }
        Ok(request.wrap_async(|call| async move { call.run()?.await }))
    })
    .unwrap();
    let count = Arc::new(AtomicUsize::new(0));
    let output = count.clone();
    ctx.on::<Wrapped>(Listener::sync(move |_, n| {
        output.fetch_add(1, Ordering::SeqCst);
        Ok(n + 1)
    }))
    .unwrap();
    let output = count.clone();
    ctx.on::<Wrapped>(Listener::sync(move |_, _| {
        output.fetch_add(1, Ordering::SeqCst);
        Ok(99)
    }))
    .unwrap();
    let call = root.bail::<Wrapped>(4).unwrap();
    let promise = call.is_promise();
    let value = call.await.unwrap();
    let mut publication = ctx.provide(Arc::new(Counter(5))).unwrap();
    let saved = Arc::new(Mutex::new(None));
    let save = saved.clone();
    ctx.on::<InternalGet>(Listener::<InternalGet>::sync(move |_, request| {
        *save.lock().unwrap() = Some(request.clone());
        let service = request.next()?.downcast::<Counter>()?;
        let n = service.call(|s, _| s.0).unwrap() + 2;
        Ok(ServiceRead::new(service.with_value(Arc::new(Counter(n)))))
    }))
    .unwrap();
    let (consumer_fiber, consumer) = owner(&root, InjectSpec::none().require::<Counter>()).await;
    let read = consumer.get::<Counter>().unwrap().call(|s, _| s.0).unwrap();
    let retained = saved.lock().unwrap().take().unwrap();
    let before = retained
        .next()
        .unwrap()
        .downcast::<Counter>()
        .unwrap()
        .call(|s, _| s.0)
        .unwrap();
    let commits = Arc::new(Mutex::new(Vec::new()));
    let output = commits.clone();
    ctx.on::<InternalSet>(Listener::<InternalSet>::sync(move |_, request| {
        if request.value::<Counter>()?.is_some_and(|s| s.0 == 0) {
            return Ok(false);
        }
        let done = request.next()?;
        output.lock().unwrap().push(
            request
                .context()
                .root()
                .get::<Counter>()
                .unwrap()
                .call(|s, _| s.0)
                .unwrap(),
        );
        Ok(done)
    }))
    .unwrap();
    let set = publication.set(Some(Arc::new(Counter(3)))).unwrap();
    let veto = publication.set(Some(Arc::new(Counter(0)))).unwrap();
    let after = retained
        .next()
        .unwrap()
        .downcast::<Counter>()
        .unwrap()
        .call(|s, _| s.0)
        .unwrap();
    consumer_fiber.dispose().await.unwrap();
    let inactive = retained.next().is_err();
    drop(retained);
    println!(
        "{}",
        json!({
            "effect_iterator_reverse":*order.lock().unwrap(), "effect_iterator_rollback":[json!(failed),json!(*rollback.lock().unwrap())],
            "effect_stream_inflight_disposal":*streaming.lock().unwrap(), "listener_registration_takeover":*redirected.lock().unwrap(),
            "listener_unknown_async_wrapper":[json!(promise),json!(value),json!(count.load(Ordering::SeqCst))],
            "service_internal_get":read,
        "service_internal_get_saved_next":[json!(before),json!(after),json!(inactive)],
            "service_internal_set":[json!(set),json!(veto),json!(root.get::<Counter>().unwrap().call(|s,_|s.0).unwrap()),json!(*commits.lock().unwrap())]
        })
    );
    owner_fiber.dispose().await.unwrap();
}
