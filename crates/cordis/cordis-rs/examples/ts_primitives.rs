//! Fixed-TS differential scenarios using the canonical authoring primitives.
use cordis_rs::{
    Context, DispatchMode, Event, EventRouting, Listener, ListenerOptions, PluginRunContext,
    Runtime, sdk::FunctionPlugin,
};
use std::{
    convert::Infallible,
    sync::{Arc, Mutex},
};
struct Number;
impl Event for Number {
    const NAME: &'static str = "number";
    type Args = i32;
    type Output = i32;
}
struct Notice;
impl Event for Notice {
    const NAME: &'static str = "notice";
    type Args = i32;
    type Output = ();
}
struct Flag;
impl Event for Flag {
    const NAME: &'static str = "flag";
    type Args = ();
    type Output = bool;
}
struct Text;
impl Event for Text {
    const NAME: &'static str = "text";
    type Args = ();
    type Output = String;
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
#[tokio::main(flavor = "current_thread")]
async fn main() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let (fiber, ctx) = owner(&root).await;
    let hits = Arc::new(Mutex::new(Vec::new()));
    let out = hits.clone();
    ctx.on::<Number>(
        ListenerOptions::global(),
        Listener::sync(move |_, n| {
            out.lock().unwrap().push(n);
            Ok(n * 2)
        }),
    )
    .unwrap();
    ctx.emit::<Number>(EventRouting::Broadcast, 1).unwrap();
    ctx.parallel::<Number>(EventRouting::Broadcast, 2)
        .await
        .unwrap();
    let serial = ctx
        .serial::<Number>(EventRouting::Broadcast, 3)
        .await
        .unwrap();
    let bail = ctx
        .bail::<Number>(EventRouting::Broadcast, 4)
        .unwrap()
        .into_value()
        .unwrap();
    let waterfall = ctx
        .waterfall::<Number, _, _>(EventRouting::Broadcast, 5, |_| async { Ok(999) })
        .await
        .unwrap();
    ctx.on::<Number>(
        ListenerOptions::global().prepend(),
        Listener::around(|_, n, next| Box::pin(async move { Ok(next.run(n).await? + 10) })),
    )
    .unwrap();
    let wrapped = ctx
        .waterfall::<Number, _, _>(EventRouting::Broadcast, 1, |_| async { Ok(999) })
        .await
        .unwrap();
    for value in [false, true] {
        ctx.on::<Flag>(
            ListenerOptions::global(),
            Listener::sync(move |_, ()| Ok(value)),
        )
        .unwrap();
    }
    ctx.on::<Text>(
        ListenerOptions::global(),
        Listener::sync(|_, ()| Ok(String::new())),
    )
    .unwrap();
    struct Zero;
    impl Event for Zero {
        const NAME: &'static str = "zero";
        type Args = ();
        type Output = i32;
    }
    for value in [0, 1] {
        ctx.on::<Zero>(
            ListenerOptions::global(),
            Listener::sync(move |_, ()| Ok(value)),
        )
        .unwrap();
    }
    let captured = Arc::new(Mutex::new(Vec::new()));
    let late = Arc::new(Mutex::new(None::<cordis_rs::EffectHandle>));
    let (out, token) = (captured.clone(), late.clone());
    ctx.on::<Notice>(
        ListenerOptions::global(),
        Listener::sync(move |_, n| {
            out.lock().unwrap().push(("early", n));
            token.lock().unwrap().as_ref().unwrap().request_dispose();
            Ok(())
        }),
    )
    .unwrap();
    let out = captured.clone();
    *late.lock().unwrap() = Some(
        ctx.once::<Notice>(
            ListenerOptions::global(),
            Listener::sync(move |_, n| {
                out.lock().unwrap().push(("late", n));
                Ok(())
            }),
        )
        .unwrap(),
    );
    let first = ctx
        .dispatch::<Notice>(EventRouting::Broadcast, 0, DispatchMode::Emit)
        .unwrap();
    let second = ctx
        .dispatch::<Notice>(EventRouting::Broadcast, 1, DispatchMode::Emit)
        .unwrap();
    first.emit().unwrap();
    second.emit().unwrap();
    ctx.emit::<Notice>(EventRouting::Broadcast, 2).unwrap();

    struct EffectNotice;
    impl Event for EffectNotice {
        const NAME: &'static str = "effect-notice";
        type Args = i32;
        type Output = ();
    }
    let order = Arc::new(Mutex::new(Vec::new()));
    let delivered = Arc::new(Mutex::new(Vec::new()));
    let (out, nested) = (order.clone(), delivered.clone());
    let stop = ctx
        .effect("outer", move |scope| {
            let listener = scope
                .on::<EffectNotice>(
                    ListenerOptions::global(),
                    Listener::sync(move |_, n| {
                        nested.lock().unwrap().push(n);
                        Ok(())
                    }),
                )
                .unwrap();
            let cleanup = out.clone();
            let nested = scope
                .effect("inner", move |_| {
                    Ok::<_, Infallible>(move || async move {
                        cleanup.lock().unwrap().push("nested");
                        Ok::<_, Infallible>(())
                    })
                })
                .unwrap();
            out.lock().unwrap().push("setup");
            Ok::<_, Infallible>(move || async move {
                out.lock().unwrap().push("returned");
                listener.dispose().await.unwrap();
                nested.close().await.unwrap();
                Ok::<_, Infallible>(())
            })
        })
        .unwrap();
    ctx.emit::<EffectNotice>(EventRouting::Broadcast, 1)
        .unwrap();
    stop.close().await.unwrap();
    ctx.emit::<EffectNotice>(EventRouting::Broadcast, 2)
        .unwrap();
    let rejected = ctx
        .plugin(
            FunctionPlugin::new("failed", |_, _: Arc<()>| async {
                Err::<(), _>(cordis_rs::CallbackError::new("startup"))
            }),
            (),
        )
        .await
        .is_err();
    struct Eager;
    impl Event for Eager {
        const NAME: &'static str = "eager";
        type Args = ();
        type Output = Option<i32>;
    }
    let starts = Arc::new(Mutex::new(Vec::new()));
    for n in [1, 2] {
        let out = starts.clone();
        ctx.on::<Eager>(
            ListenerOptions::global(),
            Listener::sync(move |_, _| {
                out.lock().unwrap().push(n);
                Ok(None)
            }),
        )
        .unwrap();
    }
    let serial_call = ctx.serial::<Eager>(EventRouting::Broadcast, ());
    starts.lock().unwrap().push(0);
    serial_call.await.unwrap();
    let parallel_call = ctx.parallel::<Eager>(EventRouting::Broadcast, ());
    starts.lock().unwrap().push(0);
    parallel_call.await.unwrap();
    let waterfall_call =
        ctx.waterfall::<Eager, _, _>(EventRouting::Broadcast, (), |_| async { Ok(Some(4)) });
    starts.lock().unwrap().push(0);
    waterfall_call.await.unwrap();
    let result = serde_json::json!({
        "primitives_eager_calls": *starts.lock().unwrap(),
        "primitives_same_listener": [*hits.lock().unwrap(), serial, bail, waterfall, wrapped],
        "primitives_bail_values": [ctx.bail::<Flag>(EventRouting::Broadcast, ()).unwrap().into_value().unwrap(),
            ctx.serial::<Flag>(EventRouting::Broadcast, ()).await.unwrap(),
            ctx.bail::<Zero>(EventRouting::Broadcast, ()).unwrap().into_value().unwrap(),
            ctx.serial::<Text>(EventRouting::Broadcast, ()).await.unwrap()],
        "primitives_bound_callbacks": *captured.lock().unwrap(),
        "primitives_nested_effect": [*order.lock().unwrap(), *delivered.lock().unwrap()],
        "primitives_startup_rejected": rejected,
    });
    fiber.dispose().await.unwrap();
    println!("{result}");
}
