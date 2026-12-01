use cordis_rs::{
    CallbackError, Context, Dispatch, DispatchMode, Event, EventRouting, FiberHandle, Listener,
    ListenerOptions, PluginRunContext, PreparedPlugin, Runtime, sdk::FunctionPlugin,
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
struct Notice;
impl Event for Notice {
    const NAME: &'static str = "admitted.notice";
    type Args = u32;
    type Output = ();
}
async fn scope(root: &Context) -> (FiberHandle, PluginRunContext) {
    let saved = Arc::new(Mutex::new(None));
    let out = saved.clone();
    let owner = root
        .spawn(
            PreparedPlugin::prepare(
                FunctionPlugin::new("admitted", move |ctx: PluginRunContext, _: Arc<()>| {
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
    (owner, ctx)
}
fn prepare(root: &Context, value: u32) -> Dispatch<Notice> {
    root.extend(true)
        .dispatch::<Notice>(EventRouting::Broadcast, value, DispatchMode::Emit)
        .unwrap()
}

#[tokio::test]
async fn admitted_members_keep_once_and_disposed_callbacks_but_later_dispatch_does_not() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let (owner, ctx) = scope(&root).await;
    let calls = Arc::new(Mutex::new(Vec::new()));
    let late = Arc::new(Mutex::new(None::<cordis_rs::EffectHandle>));
    let (out, slot, target) = (calls.clone(), late.clone(), ctx.clone());
    ctx.on::<Notice>(
        Listener::observer_sync(move |context, n| {
            out.lock().unwrap().push((
                "early",
                n,
                context
                    .caller_context()
                    .and_then(|ctx| ctx.extension::<bool>())
                    .is_some_and(|flag| *flag),
            ));
            if n == 0 {
                slot.lock().unwrap().as_ref().unwrap().request_dispose();
                let out = out.clone();
                target
                    .on::<Notice>(
                        Listener::observer_sync(move |_, n| {
                            out.lock().unwrap().push(("new", n, false));
                            Ok(())
                        })
                        .options(ListenerOptions::global()),
                    )
                    .unwrap();
            }
            Ok(())
        })
        .options(ListenerOptions::global()),
    )
    .unwrap();
    let out = calls.clone();
    *late.lock().unwrap() = Some(
        ctx.on::<Notice>(
            Listener::observer_sync(move |context, n| {
                out.lock().unwrap().push((
                    "late",
                    n,
                    context
                        .caller_context()
                        .and_then(|ctx| ctx.extension::<bool>())
                        .is_some_and(|flag| *flag),
                ));
                Ok(())
            })
            .options(ListenerOptions::global().once()),
        )
        .unwrap(),
    );
    let first = prepare(&root, 0);
    let second = prepare(&root, 1);
    first.emit_contained(|_| panic!("failure")).unwrap();
    second.emit_contained(|_| panic!("failure")).unwrap();
    root.notify_serial::<Notice>(EventRouting::Broadcast, 2)
        .await
        .unwrap();
    assert_eq!(
        *calls.lock().unwrap(),
        [
            ("early", 0, true),
            ("late", 0, true),
            ("early", 1, true),
            ("late", 1, true),
            ("early", 2, false),
            ("new", 2, false)
        ]
    );
    owner.dispose().await.unwrap();
}
#[tokio::test]
async fn abandoned_prepare_and_rejected_second_member_do_not_consume_once() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let (owner, ctx) = scope(&root).await;
    let calls = Arc::new(Mutex::new(Vec::new()));
    let out = calls.clone();
    ctx.on::<Notice>(
        Listener::observer_sync(move |_, n| {
            out.lock().unwrap().push(n);
            Ok(())
        })
        .options(ListenerOptions::global().once()),
    )
    .unwrap();
    ctx.on_dispatch::<Notice, _>(ListenerOptions::global(), |r| {
        if *r.args() == 1 {
            Err(CallbackError::new("reject second"))
        } else {
            Ok(r)
        }
    })
    .unwrap();
    let first = prepare(&root, 0);
    assert!(
        root.prepare_dispatch::<Notice>(EventRouting::Broadcast, 1, DispatchMode::Emit)
            .is_err()
    );
    drop(first);
    assert!(calls.lock().unwrap().is_empty());
    let a = prepare(&root, 2);
    let b = prepare(&root, 3);
    a.emit_contained(|_| {}).unwrap();
    b.emit_contained(|_| {}).unwrap();
    root.notify_serial::<Notice>(EventRouting::Broadcast, 4)
        .await
        .unwrap();
    assert_eq!(*calls.lock().unwrap(), [2, 3]);
    owner.dispose().await.unwrap();
}
#[tokio::test]
async fn reserved_claim_pins_retirement_until_drop_without_invoking_callback() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let (owner, ctx) = scope(&root).await;
    let capture = Arc::new(());
    let weak = Arc::downgrade(&capture);
    ctx.on::<Notice>(
        Listener::observer_sync(move |_, _| {
            std::hint::black_box(&capture);
            panic!("abandoned")
        })
        .options(ListenerOptions::global()),
    )
    .unwrap();
    let prepared = prepare(&root, 0);
    let retirement = owner.retire();
    tokio::pin!(retirement);
    assert!(
        tokio::time::timeout(Duration::from_millis(20), &mut retirement)
            .await
            .is_err()
    );
    assert!(weak.upgrade().is_some());
    drop(prepared);
    tokio::time::timeout(Duration::from_secs(2), &mut retirement)
        .await
        .unwrap()
        .unwrap();
    assert!(weak.upgrade().is_none());
}
#[tokio::test]
async fn admitted_publish_survives_owner_close_and_real_async_tail_drains() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let (owner, ctx) = scope(&root).await;
    let count = Arc::new(AtomicUsize::new(0));
    let release = Arc::new(Notify::new());
    let done = Arc::new(Notify::new());
    let (out, gate) = (count.clone(), release.clone());
    ctx.on::<Notice>(
        Listener::observer(move |context, _| {
            let (out, gate) = (out.clone(), gate.clone());
            async move {
                assert!(
                    context
                        .caller_context()
                        .and_then(|ctx| ctx.extension::<bool>())
                        .is_some_and(|flag| *flag)
                );
                out.fetch_add(1, Ordering::SeqCst);
                gate.notified().await;
                out.fetch_add(1, Ordering::SeqCst);
                Err(CallbackError::new("tail"))
            }
        })
        .options(ListenerOptions::global()),
    )
    .unwrap();
    let prepared = prepare(&root, 0);
    owner.request_dispose();
    let reported = done.clone();
    prepared
        .emit_contained(move |f| {
            assert_eq!(f.error.to_string(), "tail");
            reported.notify_one();
        })
        .unwrap();
    assert_eq!(count.load(Ordering::SeqCst), 1);
    let retirement = owner.dispose();
    tokio::pin!(retirement);
    assert!(
        tokio::time::timeout(Duration::from_millis(20), &mut retirement)
            .await
            .is_err()
    );
    release.notify_one();
    tokio::time::timeout(Duration::from_secs(2), done.notified())
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(2), &mut retirement)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(count.load(Ordering::SeqCst), 2);
}
#[tokio::test]
async fn ordinary_snapshots_still_skip_once_and_disposed_listeners() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let (owner, ctx) = scope(&root).await;
    let calls = Arc::new(AtomicUsize::new(0));
    let out = calls.clone();
    let effect = ctx
        .on::<Notice>(
            Listener::observer_sync(move |context, _| {
                assert!(
                    !context
                        .caller_context()
                        .and_then(|ctx| ctx.extension::<bool>())
                        .is_some_and(|flag| *flag)
                );
                out.fetch_add(1, Ordering::SeqCst);
                Ok(())
            })
            .options(ListenerOptions::global().once()),
        )
        .unwrap();
    let snapshot = root.select::<Notice>(EventRouting::Broadcast).unwrap();
    snapshot.clone().notify_serial(0).await.unwrap();
    snapshot.notify_serial(1).await.unwrap();
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    let out = calls.clone();
    let second = ctx
        .on::<Notice>(
            Listener::observer_sync(move |_, _| {
                out.fetch_add(1, Ordering::SeqCst);
                Ok(())
            })
            .options(ListenerOptions::global()),
        )
        .unwrap();
    let snapshot = root.select::<Notice>(EventRouting::Broadcast).unwrap();
    second.dispose().await.unwrap();
    snapshot.notify_serial(2).await.unwrap();
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    effect.dispose().await.unwrap();
    owner.dispose().await.unwrap();
}

struct Nested;
impl Event for Nested {
    const NAME: &'static str = "admitted.nested";
    type Args = u32;
    type Output = ();
}
#[tokio::test]
async fn nested_preflight_reservations_do_not_execute_or_lock_each_other() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let (owner, ctx) = scope(&root).await;
    let saved = Arc::new(Mutex::new(Vec::<Dispatch<Nested>>::new()));
    let calls = Arc::new(Mutex::new(Vec::new()));
    let out = calls.clone();
    ctx.on::<Nested>(
        Listener::observer_sync(move |context, n| {
            assert!(
                context
                    .caller_context()
                    .and_then(|ctx| ctx.extension::<bool>())
                    .is_some_and(|flag| *flag)
            );
            out.lock().unwrap().push(n);
            Ok(())
        })
        .options(ListenerOptions::global().once()),
    )
    .unwrap();
    let (nested, prepared) = (root.extend(17_u32), saved.clone());
    ctx.on_dispatch::<Notice, _>(ListenerOptions::global(), move |request| {
        let dispatch = nested
            .extend(true)
            .dispatch::<Nested>(
                EventRouting::Broadcast,
                *request.args() + 10,
                DispatchMode::Emit,
            )
            .map_err(CallbackError::with_source)?;
        prepared.lock().unwrap().push(dispatch);
        Ok(request)
    })
    .unwrap();
    let a = prepare(&root, 0);
    let b = prepare(&root, 1);
    assert!(calls.lock().unwrap().is_empty());
    a.emit_contained(|_| {}).unwrap();
    b.emit_contained(|_| {}).unwrap();
    for nested in std::mem::take(&mut *saved.lock().unwrap()) {
        nested.emit_contained(|_| {}).unwrap();
    }
    assert_eq!(*calls.lock().unwrap(), [10, 11]);
    owner.dispose().await.unwrap();
}

#[tokio::test]
async fn explicit_revoke_blocks_new_reservations_before_async_cleanup_is_polled() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let (owner, ctx) = scope(&root).await;
    let calls = Arc::new(Mutex::new(Vec::new()));
    let out = calls.clone();
    let effect = ctx
        .on::<Notice>(
            Listener::observer_sync(move |_, n| {
                out.lock().unwrap().push(n);
                Ok(())
            })
            .options(ListenerOptions::global()),
        )
        .unwrap();
    let before = prepare(&root, 0);
    let ordinary = root.select::<Notice>(EventRouting::Broadcast).unwrap();
    effect.request_dispose();
    ordinary
        .emit_now(2, |_| panic!("revoked observer"))
        .unwrap();
    root.emit::<Notice>(3).unwrap();
    let after = prepare(&root, 1);
    before.emit_contained(|_| {}).unwrap();
    after.emit_contained(|_| {}).unwrap();
    assert_eq!(*calls.lock().unwrap(), [0]);
    effect.dispose().await.unwrap();
    owner.dispose().await.unwrap();
}
