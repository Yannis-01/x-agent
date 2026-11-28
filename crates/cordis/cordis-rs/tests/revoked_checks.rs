use cordis_rs::{
    CallbackError, Context, DispatchMode, EffectHandle, Event, EventRouting, Listener,
    ListenerOptions, PluginRunContext, PreparedPlugin, Runtime, sdk::FunctionPlugin,
};
use std::{
    convert::Infallible,
    sync::{Arc, Mutex, OnceLock},
    time::Duration,
};
struct Probe;
impl Event for Probe {
    const NAME: &'static str = "revoked.probe";
    type Args = u32;
    type Output = ();
}
async fn owner(root: &Context) -> (cordis_rs::FiberHandle, PluginRunContext) {
    let saved = Arc::new(Mutex::new(None));
    let out = saved.clone();
    let fiber = root
        .spawn(
            PreparedPlugin::prepare(
                FunctionPlugin::new("revoked-check", move |ctx: PluginRunContext, _: Arc<()>| {
                    *out.lock().unwrap() = Some(ctx);
                    async { Ok::<_, Infallible>(()) }
                }),
                (),
            )
            .unwrap(),
        )
        .await
        .unwrap();
    let ctx = saved.lock().unwrap().take().unwrap();
    (fiber, ctx)
}
async fn dispatch_case(any: bool, once: bool) {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let (owner, ctx) = owner(&root).await;
    let handle = Arc::new(OnceLock::<EffectHandle>::new());
    let slot = handle.clone();
    let count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let out = count.clone();
    let nested = root.clone();
    let effect = if any {
        ctx.on_any_dispatch(
            if once {
                ListenerOptions::global().once()
            } else {
                ListenerOptions::global()
            },
            move |request| {
                if request.is_event::<Probe>() {
                    out.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    if !once {
                        slot.get().unwrap().request_dispose();
                    }
                    nested
                        .prepare_dispatch::<Probe>(EventRouting::Broadcast, 2, DispatchMode::Emit)
                        .map_err(CallbackError::with_source)?;
                }
                Ok(request)
            },
        )
        .unwrap()
    } else {
        ctx.on_dispatch::<Probe, _>(
            if once {
                ListenerOptions::global().once()
            } else {
                ListenerOptions::global()
            },
            move |request| {
                out.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                if !once {
                    slot.get().unwrap().request_dispose();
                }
                nested
                    .prepare_dispatch::<Probe>(EventRouting::Broadcast, 2, DispatchMode::Emit)
                    .map_err(CallbackError::with_source)?;
                Ok(request)
            },
        )
        .unwrap()
    };
    handle.set(effect.clone()).unwrap();
    root.prepare_dispatch::<Probe>(EventRouting::Broadcast, 1, DispatchMode::Emit)
        .unwrap();
    assert_eq!(count.load(std::sync::atomic::Ordering::SeqCst), 1);
    tokio::time::timeout(Duration::from_secs(2), effect.dispose())
        .await
        .unwrap()
        .unwrap();
    owner.dispose().await.unwrap();
}
async fn listen_case(any: bool, once: bool) {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let (owner, ctx) = owner(&root).await;
    let handle = Arc::new(OnceLock::<EffectHandle>::new());
    let slot = handle.clone();
    let nested = ctx.clone();
    let count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let out = count.clone();
    let effect = if any {
        ctx.on_any_listen(
            if once {
                ListenerOptions::global().once()
            } else {
                ListenerOptions::global()
            },
            move |request| {
                if request.is_event::<Probe>() {
                    out.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    if !once {
                        slot.get().unwrap().request_dispose();
                    }
                    nested
                        .listen::<Probe>(
                            ListenerOptions::global(),
                            Listener::observer_sync(|_, _| Ok(())),
                        )
                        .map_err(CallbackError::with_source)?;
                }
                Ok(request)
            },
        )
        .unwrap()
    } else {
        ctx.on_listen::<Probe, _>(
            if once {
                ListenerOptions::global().once()
            } else {
                ListenerOptions::global()
            },
            move |request| {
                out.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                if !once {
                    slot.get().unwrap().request_dispose();
                }
                nested
                    .listen::<Probe>(
                        ListenerOptions::global(),
                        Listener::observer_sync(|_, _| Ok(())),
                    )
                    .map_err(CallbackError::with_source)?;
                Ok(request)
            },
        )
        .unwrap()
    };
    handle.set(effect.clone()).unwrap();
    ctx.listen::<Probe>(
        ListenerOptions::global(),
        Listener::observer_sync(|_, _| Ok(())),
    )
    .unwrap();
    assert_eq!(count.load(std::sync::atomic::Ordering::SeqCst), 1);
    tokio::time::timeout(Duration::from_secs(2), effect.dispose())
        .await
        .unwrap()
        .unwrap();
    owner.dispose().await.unwrap();
}
#[tokio::test]
async fn revoked_typed_dispatch_skips_recursive_stale_entry() {
    for once in [false, true] {
        dispatch_case(false, once).await
    }
}
#[tokio::test]
async fn revoked_any_dispatch_skips_recursive_stale_entry() {
    for once in [false, true] {
        dispatch_case(true, once).await
    }
}
#[tokio::test]
async fn revoked_typed_registration_skips_recursive_stale_entry() {
    for once in [false, true] {
        listen_case(false, once).await
    }
}
#[tokio::test]
async fn revoked_any_registration_skips_recursive_stale_entry() {
    for once in [false, true] {
        listen_case(true, once).await
    }
}
