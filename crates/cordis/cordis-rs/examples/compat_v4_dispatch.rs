//! Pre-dispatch behavior shared with TS 4.0.5's internal/dispatch hook.
use cordis_rs::{
    AnyDispatchRequest, CallbackError, DispatchMode, Event, EventRouting, Listener,
    ListenerOptions, PluginRunContext, PreparedPlugin, Runtime, sdk::FunctionPlugin,
};
use std::{
    convert::Infallible,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
};
struct Notice;
impl Event for Notice {
    const NAME: &'static str = "checked.notice";
    type Args = u32;
    type Output = u32;
}
struct Snapshot;
impl Event for Snapshot {
    const NAME: &'static str = "snapshot.notice";
    type Args = u32;
    type Output = ();
}
struct Veto;
impl Event for Veto {
    const NAME: &'static str = "snapshot.veto";
    type Args = ();
    type Output = ();
}
struct Flush;
impl Event for Flush {
    const NAME: &'static str = "snapshot.flush";
    type Args = ();
    type Output = ();
}

async fn snapshot_scenarios(root: &cordis_rs::Context) -> serde_json::Value {
    let trace = Arc::new(Mutex::new(Vec::new()));
    let failures = Arc::new(Mutex::new(Vec::new()));
    let veto = Arc::new(Mutex::new(Vec::new()));
    let settled = Arc::new(Mutex::new(Vec::new()));
    let committed = Arc::new(AtomicBool::new(false));
    let checks = Arc::new(AtomicUsize::new(0));
    let gate = Arc::new(tokio::sync::Notify::new());
    let done = Arc::new(tokio::sync::Notify::new());
    let saved = Arc::new(Mutex::new(None));
    let (log, state, checked, release, stop, flush, output) = (
        trace.clone(),
        committed.clone(),
        checks.clone(),
        gate.clone(),
        veto.clone(),
        settled.clone(),
        saved.clone(),
    );
    let owner = root
        .spawn(
            PreparedPlugin::prepare(
                FunctionPlugin::new("snapshot", move |scope: PluginRunContext, _: Arc<()>| {
                    let (log, state, checked, release, stop, flush) = (
                        log.clone(),
                        state.clone(),
                        checked.clone(),
                        release.clone(),
                        stop.clone(),
                        flush.clone(),
                    );
                    *output.lock().unwrap() = Some(scope.clone());
                    async move {
                        let (target, log_check, state_check) =
                            (scope.clone(), log.clone(), state.clone());
                        scope
                            .on_dispatch::<Snapshot, _>(ListenerOptions::global(), move |request| {
                                assert!(!state_check.load(Ordering::SeqCst));
                                checked.fetch_add(1, Ordering::SeqCst);
                                let (log, state) = (log_check.clone(), state_check.clone());
                                target
                                    .listen::<Snapshot>(
                                        ListenerOptions::global(),
                                        Listener::observer_sync(move |_, value| {
                                            log.lock().unwrap().push(serde_json::json!([
                                                "added",
                                                value,
                                                state.load(Ordering::SeqCst)
                                            ]));
                                            Ok(())
                                        }),
                                    )
                                    .unwrap();
                                let value = request.args() * 2;
                                Ok(request.with_args(value))
                            })
                            .unwrap();
                        let (log_sync, state_sync) = (log.clone(), state.clone());
                        scope
                            .listen::<Snapshot>(
                                ListenerOptions::global(),
                                Listener::observer_sync(move |_, value| {
                                    log_sync.lock().unwrap().push(serde_json::json!([
                                        "sync",
                                        value,
                                        state_sync.load(Ordering::SeqCst)
                                    ]));
                                    Err(CallbackError::new("sync"))
                                }),
                            )
                            .unwrap();
                        scope
                            .listen::<Snapshot>(
                                ListenerOptions::global(),
                                Listener::observer(move |_, value| {
                                    let (log, state, release) =
                                        (log.clone(), state.clone(), release.clone());
                                    async move {
                                        log.lock().unwrap().push(serde_json::json!([
                                            "prefix",
                                            value,
                                            state.load(Ordering::SeqCst)
                                        ]));
                                        release.notified().await;
                                        log.lock().unwrap().push(serde_json::json!([
                                            "resumed",
                                            value,
                                            state.load(Ordering::SeqCst)
                                        ]));
                                        Err(CallbackError::new("async"))
                                    }
                                }),
                            )
                            .unwrap();
                        for label in ["first", "last"] {
                            let stop = stop.clone();
                            scope
                                .listen::<Veto>(
                                    ListenerOptions::global(),
                                    Listener::observer_sync(move |_, ()| {
                                        stop.lock().unwrap().push(label.to_owned());
                                        if label == "first" {
                                            Err(CallbackError::new("veto"))
                                        } else {
                                            Ok(())
                                        }
                                    }),
                                )
                                .unwrap();
                            let flush = flush.clone();
                            scope
                                .listen::<Flush>(
                                    ListenerOptions::global(),
                                    Listener::observer_sync(move |_, ()| {
                                        flush.lock().unwrap().push(label.to_owned());
                                        if label == "first" {
                                            Err(CallbackError::new("flush"))
                                        } else {
                                            Ok(())
                                        }
                                    }),
                                )
                                .unwrap();
                        }
                        Ok::<_, Infallible>(())
                    }
                }),
                (),
            )
            .unwrap(),
        )
        .await
        .unwrap();
    let (snapshot, args) = root
        .prepare_dispatch::<Snapshot>(EventRouting::Broadcast, 3, DispatchMode::Emit)
        .unwrap();
    saved
        .lock()
        .unwrap()
        .take()
        .unwrap()
        .listen::<Snapshot>(
            ListenerOptions::global(),
            Listener::observer_sync(|_, _| panic!("late listener")),
        )
        .unwrap();
    committed.store(true, Ordering::SeqCst);
    let (errors, finished) = (failures.clone(), done.clone());
    snapshot
        .emit_now_contained(args, move |failure| {
            errors.lock().unwrap().push(failure.error.to_string());
            finished.notify_one();
        })
        .unwrap();
    let front = trace.lock().unwrap().clone();
    gate.notify_one();
    while failures.lock().unwrap().len() < 2 {
        done.notified().await;
    }
    let (snapshot, args) = root
        .prepare_dispatch::<Veto>(EventRouting::Broadcast, (), DispatchMode::Emit)
        .unwrap();
    if let Err(cordis_rs::DispatchError::Callbacks(errors)) =
        snapshot.emit_now(args, |_| panic!("async veto"))
    {
        veto.lock().unwrap().push(errors[0].error.to_string());
    }
    let (snapshot, args) = root
        .prepare_dispatch::<Flush>(EventRouting::Broadcast, (), DispatchMode::Parallel)
        .unwrap();
    let rejected = match snapshot.emit_parallel(args).await {
        Err(cordis_rs::DispatchError::Callbacks(errors)) => errors.len(),
        _ => 0,
    };
    owner.dispose().await.unwrap();
    serde_json::json!({
        "dispatch_snapshot_front": front,
        "dispatch_snapshot_complete": *trace.lock().unwrap(),
        "dispatch_snapshot_checks": checks.load(Ordering::SeqCst),
        "dispatch_snapshot_failures": *failures.lock().unwrap(),
        "dispatch_snapshot_veto": *veto.lock().unwrap(),
        "dispatch_snapshot_settled": [serde_json::json!(*settled.lock().unwrap()), serde_json::json!(rejected)],
    })
}
struct Query;
impl Event for Query {
    const NAME: &'static str = "checked.query";
    type Args = u32;
    type Output = u32;
}
struct Waterfall;
impl Event for Waterfall {
    const NAME: &'static str = "checked.waterfall";
    type Args = u32;
    type Output = u32;
}
fn check(request: AnyDispatchRequest, modes: &Mutex<Vec<&'static str>>) -> AnyDispatchRequest {
    // Match the same named-event guard as the fixed TS scenario. Other framework
    // control events do not carry these u32 arguments and are outside this probe.
    if !(request.is_event::<Notice>()
        || request.is_event::<Query>()
        || request.is_event::<Waterfall>())
    {
        return request;
    }
    let mode = match request.mode() {
        DispatchMode::Emit | DispatchMode::NotifySerial | DispatchMode::Parallel => "emit",
        DispatchMode::Serial => "serial",
        DispatchMode::Bail => "bail",
        DispatchMode::Waterfall => "waterfall",
        _ => panic!("unmeasured dispatch mode"),
    };
    modes.lock().unwrap().push(mode);
    let value = *request.args::<u32>().unwrap() * 2;
    request.with_args(value).unwrap()
}
#[tokio::main(flavor = "current_thread")]
async fn main() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let values = Arc::new(Mutex::new(Vec::new()));
    let modes = Arc::new(Mutex::new(Vec::new()));
    let (observed, recorded) = (values.clone(), modes.clone());
    let plugin = FunctionPlugin::new(
        "dispatch-oracle",
        move |scope: PluginRunContext, _: Arc<()>| {
            let (observed, recorded) = (observed.clone(), recorded.clone());
            async move {
                let (output, log, target) = (observed.clone(), recorded.clone(), scope.clone());
                let first = AtomicBool::new(true);
                scope
                    .on_any_dispatch(ListenerOptions::global(), move |request| {
                        let notice = request.is_event::<Notice>();
                        let request = check(request, &log);
                        if notice && first.swap(false, Ordering::AcqRel) {
                            let output = output.clone();
                            target
                                .listen::<Notice>(
                                    ListenerOptions::global(),
                                    Listener::observer_sync(move |_, value| {
                                        output.lock().unwrap().push(value);
                                        Ok(())
                                    }),
                                )
                                .unwrap();
                        }
                        Ok(request)
                    })
                    .unwrap();
                scope
                    .listen::<Query>(
                        ListenerOptions::global(),
                        Listener::responder_sync(|_, value| Ok(Some(value))),
                    )
                    .unwrap();
                scope
                    .listen::<Waterfall>(
                        ListenerOptions::global(),
                        Listener::around(|_, value, next| {
                            Box::pin(async move { Ok(value + next.run(value).await?) })
                        }),
                    )
                    .unwrap();
                Ok::<_, Infallible>(())
            }
        },
    );
    let owner = root
        .spawn(PreparedPlugin::prepare(plugin, ()).unwrap())
        .await
        .unwrap();
    root.emit_now::<Notice>(EventRouting::Broadcast, 3).unwrap();
    root.emit_parallel::<Notice>(EventRouting::Broadcast, 4)
        .await
        .unwrap();
    let query = [
        root.query::<Query>(EventRouting::Broadcast, 5)
            .await
            .unwrap()
            .unwrap(),
        root.query_sync_with::<Query>(EventRouting::Broadcast, 6, |_| true)
            .unwrap()
            .unwrap(),
    ];
    let waterfall = root
        .waterfall::<Waterfall, _, _>(EventRouting::Broadcast, 3, |_| async { Ok(1) })
        .await
        .unwrap();
    owner.dispose().await.unwrap();
    let mut result = snapshot_scenarios(&root).await;
    result.as_object_mut().unwrap().extend(serde_json::json!({"dispatch_checked_arguments":*values.lock().unwrap(),"dispatch_checked_modes":*modes.lock().unwrap(),"dispatch_checked_query":query,"dispatch_checked_waterfall":waterfall}).as_object().unwrap().clone());
    println!("{result}");
}
