use cordis_rs::{
    Event, EventRouting, Listener, ListenerOptions, PluginRunContext, PreparedPlugin, Runtime,
    sdk::FunctionPlugin,
};
use serde_json::json;
use std::{
    convert::Infallible,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
};
struct Signal;
impl Event for Signal {
    const NAME: &'static str = "oracle.startup";
    type Args = ();
    type Output = ();
}
struct Once;
impl Event for Once {
    const NAME: &'static str = "oracle.startup.once";
    type Args = ();
    type Output = ();
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let (calls, dispatch, registration, once) = (
        Arc::new(AtomicUsize::new(0)),
        Arc::new(AtomicUsize::new(0)),
        Arc::new(AtomicUsize::new(0)),
        Arc::new(AtomicUsize::new(0)),
    );
    let during = Arc::new(Mutex::new(None));
    let plugin = FunctionPlugin::new("startup-probe", {
        let (calls, dispatch, registration, once, during) = (
            calls.clone(),
            dispatch.clone(),
            registration.clone(),
            once.clone(),
            during.clone(),
        );
        move |scope: PluginRunContext, _: Arc<()>| {
            let (calls, dispatch, registration, once, during) = (
                calls.clone(),
                dispatch.clone(),
                registration.clone(),
                once.clone(),
                during.clone(),
            );
            async move {
                let (check, register) = (dispatch.clone(), registration.clone());
                scope
                    .on_any_dispatch(ListenerOptions::global(), move |request| {
                        if request.is_event::<Signal>() {
                            check.fetch_add(1, Ordering::SeqCst);
                        }
                        Ok(request)
                    })
                    .unwrap();
                scope
                    .on_any_listen(ListenerOptions::global(), move |request| {
                        if request.is_event::<Signal>() {
                            register.fetch_add(1, Ordering::SeqCst);
                        }
                        Ok(request)
                    })
                    .unwrap();
                let called = calls.clone();
                scope
                    .listen::<Signal>(
                        ListenerOptions::global(),
                        Listener::observer_sync(move |_, ()| {
                            called.fetch_add(1, Ordering::SeqCst);
                            Ok(())
                        }),
                    )
                    .unwrap();
                let called = once.clone();
                scope
                    .listen::<Once>(
                        ListenerOptions::global().once(),
                        Listener::observer_sync(move |_, ()| {
                            called.fetch_add(1, Ordering::SeqCst);
                            Ok(())
                        }),
                    )
                    .unwrap();
                scope
                    .emit_now::<Signal>(EventRouting::Broadcast, ())
                    .unwrap();
                scope.emit_now::<Once>(EventRouting::Broadcast, ()).unwrap();
                scope.emit_now::<Once>(EventRouting::Broadcast, ()).unwrap();
                *during.lock().unwrap() = Some([
                    calls.load(Ordering::SeqCst),
                    dispatch.load(Ordering::SeqCst),
                    registration.load(Ordering::SeqCst),
                    once.load(Ordering::SeqCst),
                ]);
                Ok::<_, Infallible>(())
            }
        }
    });
    let context = runtime.context();
    let fiber = context
        .spawn(PreparedPlugin::prepare(plugin, ()).unwrap())
        .await
        .unwrap();
    assert_eq!(fiber.state().state, cordis_rs::FiberState::Active);
    context
        .emit_now::<Signal>(EventRouting::Broadcast, ())
        .unwrap();
    context
        .emit_now::<Once>(EventRouting::Broadcast, ())
        .unwrap();
    let before = during.lock().unwrap().unwrap();
    let output = json!({
        "startup_own_listener":[before[0],calls.load(Ordering::SeqCst)],
        "startup_own_dispatch_check":[before[1],dispatch.load(Ordering::SeqCst)],
        "startup_own_registration_check":[before[2],registration.load(Ordering::SeqCst)],
        "startup_once_not_repeated":[before[3],once.load(Ordering::SeqCst)],
    });
    fiber.dispose().await.unwrap();
    assert!(context.registry().is_empty());
    println!("{output}");
}
