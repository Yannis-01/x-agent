//! The shared callback engine preserves both public admission contracts.
use cordis_rs::{
    CallbackError, Context, DispatchError, DispatchMode, Event, EventRouting, Listener,
    ListenerKind, ListenerOptions, PluginRunContext, Runtime, sdk::FunctionPlugin,
};
use std::{
    convert::Infallible,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
};

struct Flag;
impl Event for Flag {
    const NAME: &'static str = "invocation.flag";
    type Args = ();
    type Output = bool;
}
struct Pipeline;
impl Event for Pipeline {
    const NAME: &'static str = "invocation.pipeline";
    type Args = i32;
    type Output = i32;
}

async fn owner(root: &Context) -> (cordis_rs::FiberHandle, PluginRunContext) {
    let captured = Arc::new(Mutex::new(None));
    let output = captured.clone();
    let fiber = root
        .plugin(
            FunctionPlugin::new("invocation owner", move |ctx, _: Arc<()>| {
                *output.lock().unwrap() = Some(ctx);
                async { Ok::<_, Infallible>(()) }
            }),
            (),
        )
        .await
        .unwrap();
    let context = captured.lock().unwrap().take().unwrap();
    (fiber, context)
}

#[tokio::test]
async fn late_query_and_bound_serial_keep_their_result_and_start_policies() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let (fiber, ctx) = owner(&root).await;
    let hits = Arc::new(AtomicUsize::new(0));
    let first = hits.clone();
    ctx.on::<Flag>(Listener::sync(move |_, ()| {
        first.fetch_add(1, Ordering::SeqCst);
        Ok(false)
    }))
    .unwrap();
    let second = hits.clone();
    ctx.on::<Flag>(Listener::sync(move |_, ()| {
        second.fetch_add(10, Ordering::SeqCst);
        Ok(true)
    }))
    .unwrap();

    let legacy = root
        .select::<Flag>(EventRouting::Broadcast)
        .unwrap()
        .query(());
    assert_eq!(hits.load(Ordering::SeqCst), 0);
    assert_eq!(legacy.await.unwrap(), Some(false));
    assert_eq!(hits.load(Ordering::SeqCst), 1);
    let canonical = root.serial::<Flag>(());
    assert_eq!(hits.load(Ordering::SeqCst), 2);
    assert_eq!(canonical.await.unwrap(), Some(true));
    assert_eq!(hits.load(Ordering::SeqCst), 12);
    fiber.dispose().await.unwrap();
}

#[tokio::test]
async fn dropping_a_bound_once_capture_preserves_late_admission() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let (fiber, ctx) = owner(&root).await;
    let hits = Arc::new(AtomicUsize::new(0));
    let output = hits.clone();
    ctx.once::<Flag>(Listener::sync(move |_, ()| {
        output.fetch_add(1, Ordering::SeqCst);
        Ok(true)
    }))
    .unwrap();

    let late = root.select::<Flag>(EventRouting::Broadcast).unwrap();
    let retained = root
        .dispatch::<Flag>(EventRouting::Broadcast, (), DispatchMode::Serial)
        .unwrap();
    drop(retained);
    assert_eq!(hits.load(Ordering::SeqCst), 0);
    assert_eq!(late.clone().query(()).await.unwrap(), Some(true));
    assert_eq!(late.query(()).await.unwrap(), None);
    assert_eq!(root.serial::<Flag>(()).await.unwrap(), None);
    assert_eq!(hits.load(Ordering::SeqCst), 1);
    fiber.dispose().await.unwrap();
}

#[tokio::test]
async fn legacy_single_use_and_canonical_reusable_next_share_callback_execution() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let (fiber, ctx) = owner(&root).await;
    ctx.on::<Pipeline>(Listener::mapper(|_, value| async move { Ok(value + 1) }))
        .unwrap();
    ctx.on::<Pipeline>(Listener::around(|_, value, next| {
        Box::pin(async move {
            let first = next.run(value).await?;
            match next.run(value + 1).await {
                Ok(second) => Ok(first + second),
                Err(_) => Ok(first),
            }
        })
    }))
    .unwrap();

    let terminal_owned = String::from("FnOnce terminal");
    let legacy = root
        .select::<Pipeline>(EventRouting::Broadcast)
        .unwrap()
        .waterfall(2, move |value| async move {
            drop(terminal_owned);
            Ok(value)
        })
        .await
        .unwrap();
    assert_eq!(legacy, 3);
    assert_eq!(
        root.waterfall::<Pipeline, _, _>(2, |value| async move { Ok(value) })
            .await
            .unwrap(),
        7
    );
    fiber.dispose().await.unwrap();
}

#[tokio::test]
async fn normalized_callback_roles_preserve_metadata_and_dispatch_eligibility() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let (fiber, ctx) = owner(&root).await;
    let hits = Arc::new(AtomicUsize::new(0));
    let count = hits.clone();
    let callback = Listener::<Flag>::new(move |_, ()| {
        count.fetch_add(1, Ordering::SeqCst);
        async { Ok(false) }
    });
    let count = hits.clone();
    let sync = Listener::<Flag>::sync(move |_, ()| {
        count.fetch_add(2, Ordering::SeqCst);
        Ok(false)
    });
    let count = hits.clone();
    let observer = Listener::<Flag>::observer(move |_, ()| {
        count.fetch_add(4, Ordering::SeqCst);
        async { Ok(()) }
    });
    let count = hits.clone();
    let sync_observer = Listener::<Flag>::observer_sync(move |_, ()| {
        count.fetch_add(8, Ordering::SeqCst);
        Ok(())
    });
    let count = hits.clone();
    let responder = Listener::<Flag>::responder(move |_, ()| {
        count.fetch_add(16, Ordering::SeqCst);
        async { Ok(Some(false)) }
    });
    let count = hits.clone();
    let sync_responder = Listener::<Flag>::responder_sync(move |_, ()| {
        count.fetch_add(32, Ordering::SeqCst);
        Ok(None)
    });
    for listener in [
        callback,
        sync,
        observer,
        sync_observer,
        responder,
        sync_responder,
    ] {
        ctx.on(listener.options(ListenerOptions::global().priority(7)))
            .unwrap();
    }
    let metadata = root.event_listeners();
    let listeners: Vec<_> = metadata
        .iter()
        .filter(|entry| entry.event_name() == Flag::NAME)
        .collect();
    assert_eq!(listeners.len(), 6);
    for kind in [
        ListenerKind::Callback,
        ListenerKind::SyncCallback,
        ListenerKind::Observer,
        ListenerKind::SyncObserver,
        ListenerKind::Responder,
        ListenerKind::SyncResponder,
    ] {
        let entry = listeners.iter().find(|entry| entry.kind() == kind).unwrap();
        assert_eq!(entry.priority(), 7);
    }
    root.select::<Flag>(EventRouting::Broadcast)
        .unwrap()
        .notify_serial(())
        .await
        .unwrap();
    assert_eq!(hits.load(Ordering::SeqCst), 15);
    root.parallel::<Flag>(()).await.unwrap();
    assert_eq!(hits.load(Ordering::SeqCst), 78);
    assert_eq!(
        root.select::<Flag>(EventRouting::Broadcast)
            .unwrap()
            .query_with((), |_| false)
            .await
            .unwrap(),
        None
    );
    assert_eq!(hits.load(Ordering::SeqCst), 129);
    assert_eq!(root.serial::<Flag>(()).await.unwrap(), None);
    assert_eq!(hits.load(Ordering::SeqCst), 192);
    fiber.dispose().await.unwrap();
}

#[tokio::test]
async fn normalized_async_constructors_preserve_prefix_and_promise_results() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let (fiber, ctx) = owner(&root).await;
    let hits = Arc::new(AtomicUsize::new(0));
    let count = hits.clone();
    let callback = Listener::<Flag>::new(move |_, ()| {
        count.fetch_add(1, Ordering::SeqCst);
        async { Ok(false) }
    });
    let count = hits.clone();
    let observer = Listener::<Flag>::observer(move |_, ()| {
        count.fetch_add(1, Ordering::SeqCst);
        async { Ok(()) }
    });
    let count = hits.clone();
    let responder = Listener::<Flag>::responder(move |_, ()| {
        count.fetch_add(1, Ordering::SeqCst);
        async { Ok(Some(false)) }
    });
    for (index, (listener, output)) in [
        (callback, Some(false)),
        (observer, None),
        (responder, Some(false)),
    ]
    .into_iter()
    .enumerate()
    {
        let disposer = ctx.on(listener).unwrap();
        let result = root.bail::<Flag>(()).unwrap();
        assert!(result.is_promise());
        assert_eq!(hits.load(Ordering::SeqCst), index + 1);
        assert_eq!(result.await.unwrap(), output);
        disposer.dispose().await.unwrap();
    }
    fiber.dispose().await.unwrap();
}

#[tokio::test]
async fn normalized_synchronous_constructors_keep_errors_in_the_call_front() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let (fiber, ctx) = owner(&root).await;
    let hits = Arc::new(AtomicUsize::new(0));
    let count = hits.clone();
    let callback = Listener::<Flag>::sync(move |_, ()| {
        count.fetch_add(1, Ordering::SeqCst);
        Err(CallbackError::new("sync callback"))
    });
    let count = hits.clone();
    let observer = Listener::<Flag>::observer_sync(move |_, ()| {
        count.fetch_add(1, Ordering::SeqCst);
        Err(CallbackError::new("sync observer"))
    });
    let count = hits.clone();
    let responder = Listener::<Flag>::responder_sync(move |_, ()| {
        count.fetch_add(1, Ordering::SeqCst);
        Err(CallbackError::new("sync responder"))
    });
    for (index, listener) in [callback, observer, responder].into_iter().enumerate() {
        let failure = ctx.on(listener).unwrap();
        let count = hits.clone();
        let later = ctx
            .on::<Flag>(Listener::sync(move |_, ()| {
                count.fetch_add(100, Ordering::SeqCst);
                Ok(true)
            }))
            .unwrap();
        assert!(
            matches!(root.emit::<Flag>(()), Err(DispatchError::Callbacks(errors)) if errors.len() == 1)
        );
        assert_eq!(hits.load(Ordering::SeqCst), index * 2 + 1);
        assert!(
            matches!(root.bail::<Flag>(()), Err(DispatchError::Callbacks(errors)) if errors.len() == 1)
        );
        assert_eq!(hits.load(Ordering::SeqCst), index * 2 + 2);
        failure.dispose().await.unwrap();
        later.dispose().await.unwrap();
    }
    fiber.dispose().await.unwrap();
}
