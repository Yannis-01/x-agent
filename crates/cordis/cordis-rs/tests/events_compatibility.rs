use cordis_rs::compat::v4::Context as TsContext;
use cordis_rs::{
    Event, EventRouting, Listener, ListenerOptions, PluginRunContext, PreparedPlugin, Runtime,
    sdk::FunctionPlugin,
};
use std::{
    convert::Infallible,
    sync::{Arc, Mutex},
};

struct Ping;
impl Event for Ping {
    const NAME: &'static str = "compat.ping";
    type Args = u32;
    type Output = u32;
}

#[tokio::test]
async fn broadcast_scoped_global_and_retained_selection_have_explicit_boundaries() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let values = Arc::new(Mutex::new(Vec::new()));
    let contexts = Arc::new(Mutex::new(Vec::new()));
    let (output, views) = (values.clone(), contexts.clone());
    let plugin = FunctionPlugin::new(
        "listener",
        move |ctx: PluginRunContext, config: Arc<(u32, ListenerOptions)>| {
            let (output, views) = (output.clone(), views.clone());
            async move {
                views.lock().unwrap().push(ctx.clone());
                ctx.listen::<Ping>(
                    config.1,
                    Listener::observer(move |_, value| {
                        output.lock().unwrap().push((config.0, value));
                        std::future::ready(Ok(()))
                    }),
                )
                .unwrap();
                Ok::<_, Infallible>(())
            }
        },
    );
    let root = runtime.context();
    let first = root
        .spawn(PreparedPlugin::prepare(plugin.clone(), (1, ListenerOptions::scoped())).unwrap())
        .await
        .unwrap();
    let second = root
        .spawn(PreparedPlugin::prepare(plugin.clone(), (2, ListenerOptions::scoped())).unwrap())
        .await
        .unwrap();
    let global = root
        .spawn(PreparedPlugin::prepare(plugin, (3, ListenerOptions::global())).unwrap())
        .await
        .unwrap();
    let scope = contexts.lock().unwrap()[0].event_scope().clone();
    root.notify_serial::<Ping>(EventRouting::GlobalOnly, 0)
        .await
        .unwrap();
    assert_eq!(*values.lock().unwrap(), vec![(3, 0)]);
    values.lock().unwrap().clear();
    root.notify_serial::<Ping>(EventRouting::TargetAndAncestors(scope), 7)
        .await
        .unwrap();
    assert_eq!(*values.lock().unwrap(), vec![(1, 7), (3, 7)]);
    values.lock().unwrap().clear();
    let selected = root.select::<Ping>(EventRouting::Broadcast).unwrap();
    assert_eq!(selected.len(), 3);
    selected.clone().notify_serial(8).await.unwrap();
    assert_eq!(*values.lock().unwrap(), vec![(1, 8), (2, 8), (3, 8)]);
    first.dispose().await.unwrap();
    values.lock().unwrap().clear();
    selected.emit_parallel(9).await.unwrap();
    assert_eq!(*values.lock().unwrap(), vec![(2, 9), (3, 9)]);
    assert_eq!(
        root.select::<Ping>(EventRouting::Broadcast).unwrap().len(),
        2
    );
    let other = Runtime::new(tokio::runtime::Handle::current());
    assert!(
        root.select::<Ping>(EventRouting::TargetAndAncestors(
            other.context().event_scope().clone()
        ))
        .is_err()
    );
    second.dispose().await.unwrap();
    global.dispose().await.unwrap();
    assert!(
        root.select::<Ping>(EventRouting::Broadcast)
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn prepend_reverses_head_insertions_and_once_disappears_from_new_selection() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let values = Arc::new(Mutex::new(Vec::new()));
    let output = values.clone();
    let plugin = FunctionPlugin::new("prepend", move |ctx: PluginRunContext, _: Arc<()>| {
        let output = output.clone();
        async move {
            for (value, options) in [
                (1, ListenerOptions::scoped()),
                (2, ListenerOptions::scoped().prepend()),
                (3, ListenerOptions::scoped().prepend().once()),
                (4, ListenerOptions::scoped()),
            ] {
                let output = output.clone();
                ctx.listen::<Ping>(
                    options,
                    Listener::observer(move |_, _| {
                        output.lock().unwrap().push(value);
                        std::future::ready(Ok(()))
                    }),
                )
                .unwrap();
            }
            Ok::<_, Infallible>(())
        }
    });
    let root = runtime.context();
    let fiber = root
        .spawn(PreparedPlugin::prepare(plugin, ()).unwrap())
        .await
        .unwrap();
    let selected = root.select::<Ping>(EventRouting::Broadcast).unwrap();
    selected.clone().notify_serial(0).await.unwrap();
    assert_eq!(*values.lock().unwrap(), vec![3, 2, 1, 4]);
    assert_eq!(
        root.select::<Ping>(EventRouting::Broadcast).unwrap().len(),
        3
    );
    values.lock().unwrap().clear();
    selected.notify_serial(0).await.unwrap();
    assert_eq!(*values.lock().unwrap(), vec![2, 1, 4]);
    fiber.dispose().await.unwrap();
}

struct BoolSignal;
impl Event for BoolSignal {
    const NAME: &'static str = "compat.bool";
    type Args = ();
    type Output = bool;
}
struct IntegerSignal;
impl Event for IntegerSignal {
    const NAME: &'static str = "compat.integer";
    type Args = ();
    type Output = i32;
}
struct TextSignal;
impl Event for TextSignal {
    const NAME: &'static str = "compat.text";
    type Args = ();
    type Output = String;
}

#[tokio::test]
async fn typed_bail_and_serial_continue_false_but_return_zero_and_empty_strings() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let calls = Arc::new(Mutex::new(Vec::new()));
    let output = calls.clone();
    let plugin = FunctionPlugin::new("bail", move |ctx: PluginRunContext, _: Arc<()>| {
        let output = output.clone();
        async move {
            let log = output.clone();
            ctx.listen::<BoolSignal>(
                ListenerOptions::scoped(),
                Listener::responder_sync(move |_, _| {
                    log.lock().unwrap().push(0);
                    Ok(Some(false))
                }),
            )
            .unwrap();
            let log = output.clone();
            ctx.listen::<BoolSignal>(
                ListenerOptions::scoped(),
                Listener::responder(move |_, _| {
                    let log = log.clone();
                    async move {
                        log.lock().unwrap().push(1);
                        Ok(Some(false))
                    }
                }),
            )
            .unwrap();
            let log = output.clone();
            ctx.listen::<BoolSignal>(
                ListenerOptions::scoped(),
                Listener::responder_sync(move |_, _| {
                    log.lock().unwrap().push(2);
                    Ok(Some(true))
                }),
            )
            .unwrap();
            ctx.listen::<IntegerSignal>(
                ListenerOptions::scoped(),
                Listener::responder_sync(|_, _| Ok(Some(0))),
            )
            .unwrap();
            ctx.listen::<IntegerSignal>(
                ListenerOptions::scoped(),
                Listener::responder_sync(|_, _| panic!("zero must bail before this callback")),
            )
            .unwrap();
            ctx.listen::<TextSignal>(
                ListenerOptions::scoped(),
                Listener::responder_sync(|_, _| Ok(Some(String::new()))),
            )
            .unwrap();
            ctx.listen::<TextSignal>(
                ListenerOptions::scoped(),
                Listener::responder_sync(|_, _| panic!("empty string must bail")),
            )
            .unwrap();
            Ok::<_, Infallible>(())
        }
    });
    let root = runtime.context();
    let fiber = root
        .spawn(PreparedPlugin::prepare(plugin, ()).unwrap())
        .await
        .unwrap();
    assert_eq!(
        TsContext::root(root.clone())
            .serial::<BoolSignal>(EventRouting::Broadcast, ())
            .await
            .unwrap(),
        Some(true)
    );
    assert_eq!(*calls.lock().unwrap(), vec![0, 1, 2]);
    calls.lock().unwrap().clear();
    let promise = TsContext::root(root.clone())
        .bail::<BoolSignal>(EventRouting::Broadcast, ())
        .unwrap();
    assert!(promise.is_promise());
    assert_eq!(promise.await.unwrap(), Some(false));
    assert_eq!(*calls.lock().unwrap(), vec![0, 1]);
    calls.lock().unwrap().clear();
    // The old role-filtered synchronous query remains an explicit extension.
    assert_eq!(
        root.select::<BoolSignal>(EventRouting::Broadcast)
            .unwrap()
            .query_sync_with((), |value| *value)
            .unwrap(),
        Some(true)
    );
    assert_eq!(*calls.lock().unwrap(), vec![0, 2]);
    assert_eq!(
        root.query::<BoolSignal>(EventRouting::Broadcast, ())
            .await
            .unwrap(),
        Some(false)
    );
    assert_eq!(
        TsContext::root(root.clone())
            .bail::<IntegerSignal>(EventRouting::Broadcast, ())
            .unwrap()
            .into_value()
            .unwrap(),
        Some(0)
    );
    assert_eq!(
        TsContext::root(root.clone())
            .serial::<TextSignal>(EventRouting::Broadcast, ())
            .await
            .unwrap(),
        Some(String::new())
    );
    fiber.dispose().await.unwrap();
}

#[tokio::test]
async fn synchronous_callback_panics_are_isolated_and_release_the_invocation_claim() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let calls = Arc::new(Mutex::new(Vec::new()));
    let output = calls.clone();
    let plugin = FunctionPlugin::new("sync-errors", move |ctx: PluginRunContext, _: Arc<()>| {
        let output = output.clone();
        async move {
            ctx.listen::<Ping>(
                ListenerOptions::scoped(),
                Listener::observer_sync(|_, _| panic!("observer panic")),
            )
            .unwrap();
            ctx.listen::<Ping>(
                ListenerOptions::scoped(),
                Listener::observer_sync(move |_, value| {
                    output.lock().unwrap().push(value);
                    Ok(())
                }),
            )
            .unwrap();
            ctx.listen::<IntegerSignal>(
                ListenerOptions::scoped(),
                Listener::responder_sync(|_, _| panic!("responder panic")),
            )
            .unwrap();
            ctx.listen::<IntegerSignal>(
                ListenerOptions::scoped(),
                Listener::responder_sync(|_, _| Ok(Some(2))),
            )
            .unwrap();
            Ok::<_, Infallible>(())
        }
    });
    let root = runtime.context();
    let fiber = root
        .spawn(PreparedPlugin::prepare(plugin, ()).unwrap())
        .await
        .unwrap();
    assert!(
        root.notify_serial::<Ping>(EventRouting::Broadcast, 7)
            .await
            .is_err()
    );
    assert_eq!(*calls.lock().unwrap(), vec![7]);
    assert!(
        TsContext::root(root.clone())
            .bail::<IntegerSignal>(EventRouting::Broadcast, ())
            .is_err()
    );
    assert!(fiber.dispose().await.unwrap().cleanup_failures.is_empty());
}
#[tokio::test]
async fn emit_now_runs_async_prefixes_synchronously_and_does_not_await_suspension() {
    use cordis_rs::{
        Event, EventRouting, Listener, ListenerOptions, PluginRunContext, PreparedPlugin, Runtime,
        sdk::FunctionPlugin,
    };
    use std::convert::Infallible;
    use std::sync::{Arc, Mutex};
    struct Tick;
    impl Event for Tick {
        const NAME: &'static str = "emit-now.tick";
        type Args = ();
        type Output = ();
    }
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let history = Arc::new(Mutex::new(Vec::new()));
    let export = history.clone();
    let release = Arc::new(tokio::sync::Semaphore::new(0));
    let gate = release.clone();
    let plugin = FunctionPlugin::new("now", move |ctx: PluginRunContext, _: Arc<()>| {
        let history = export.clone();
        let gate = gate.clone();
        async move {
            let log = history.clone();
            ctx.listen(
                ListenerOptions::scoped(),
                Listener::<Tick>::observer(move |_, _| {
                    let log = log.clone();
                    let gate = gate.clone();
                    async move {
                        log.lock().unwrap().push(1);
                        gate.acquire().await.unwrap().forget();
                        log.lock().unwrap().push(3);
                        Ok(())
                    }
                }),
            )
            .unwrap();
            ctx.listen(
                ListenerOptions::scoped(),
                Listener::<Tick>::observer_sync(move |_, _| {
                    history.lock().unwrap().push(2);
                    Ok(())
                }),
            )
            .unwrap();
            Ok::<_, Infallible>(())
        }
    });
    let fiber = runtime
        .context()
        .spawn(PreparedPlugin::prepare(plugin, ()).unwrap())
        .await
        .unwrap();
    runtime
        .context()
        .emit_now::<Tick>(EventRouting::Broadcast, ())
        .unwrap();
    assert_eq!(*history.lock().unwrap(), [1, 2]);
    release.add_permits(1);
    for _ in 0..20 {
        if history.lock().unwrap().len() == 3 {
            break;
        }
        tokio::task::yield_now().await;
    }
    assert_eq!(*history.lock().unwrap(), [1, 2, 3]);
    fiber.dispose().await.unwrap();
}
