use cordis_rs::{
    Context, Event, EventRouting, Listener, ListenerOptions, PluginRunContext, PreparedPlugin,
    Runtime, sdk::FunctionPlugin,
};
use std::{
    convert::Infallible,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
};
struct Message;
impl Event for Message {
    const NAME: &'static str = "inventory.message";
    type Args = ();
    type Output = ();
}
async fn scope(root: &Context) -> (cordis_rs::FiberHandle, PluginRunContext) {
    let saved = Arc::new(Mutex::new(None));
    let out = saved.clone();
    let owner = root
        .spawn(
            PreparedPlugin::prepare(
                FunctionPlugin::new(
                    "listener-owner",
                    move |ctx: PluginRunContext, _: Arc<()>| {
                        *out.lock().unwrap() = Some(ctx);
                        async { Ok::<_, Infallible>(()) }
                    },
                ),
                (),
            )
            .unwrap(),
        )
        .await
        .unwrap();
    let context = saved.lock().unwrap().take().unwrap();
    (owner, context)
}
#[tokio::test]
async fn inventory_preserves_registration_context_and_never_claims_once_callbacks() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let (owner, ctx) = scope(&root.with_extension(String::from("inspector-view"))).await;
    let hits = Arc::new(AtomicUsize::new(0));
    let calls = hits.clone();
    let once = ctx
        .listen::<Message>(
            ListenerOptions::global().once(),
            Listener::observer_sync(move |_, _| {
                calls.fetch_add(1, Ordering::SeqCst);
                Ok(())
            }),
        )
        .unwrap();
    ctx.on_dispatch::<Message, _>(ListenerOptions::global(), Ok)
        .unwrap();
    ctx.on_any_dispatch(ListenerOptions::global(), Ok).unwrap();
    ctx.on_any_listen(ListenerOptions::global(), Ok).unwrap();
    let old = root.event_listeners();
    assert_eq!(old.len(), 4);
    assert!(
        old.windows(2)
            .all(|r| r[0].registration() < r[1].registration())
    );
    let row = old.iter().find(|r| r.is_once()).unwrap();
    assert_eq!(row.event_name(), Message::NAME);
    assert_eq!(
        row.context()
            .unwrap()
            .extension::<String>()
            .unwrap()
            .as_str(),
        "inspector-view"
    );
    assert_eq!(row.owner(), Some(owner.id()));
    assert_eq!(hits.load(Ordering::SeqCst), 0);
    assert_eq!(root.event_listeners().len(), 4);
    assert_eq!(hits.load(Ordering::SeqCst), 0);
    root.emit_now::<Message>(EventRouting::Broadcast, ())
        .unwrap();
    assert_eq!(hits.load(Ordering::SeqCst), 1);
    assert_eq!(root.event_listeners().len(), 3);
    assert_eq!(old.len(), 4);
    once.dispose().await.unwrap();
    owner.dispose().await.unwrap();
    assert!(root.event_listeners().is_empty());
}
#[tokio::test]
async fn namespace_and_private_startup_metadata_remain_isolated() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let ns = root.new_event_namespace();
    let local = root.with_event_namespace(ns).unwrap();
    let (owner, ctx) = scope(&local).await;
    ctx.listen::<Message>(
        ListenerOptions::global(),
        Listener::observer_sync(|_, _| Ok(())),
    )
    .unwrap();
    assert!(root.event_listeners().is_empty());
    assert_eq!(local.event_listeners().len(), 1);
    let (send, receive) = tokio::sync::oneshot::channel();
    let sender = Arc::new(Mutex::new(Some(send)));
    let target = root.clone();
    let mount = tokio::spawn(async move {
        target
            .spawn(
                PreparedPlugin::prepare(
                    FunctionPlugin::new(
                        "private-listener",
                        move |ctx: PluginRunContext, _: Arc<()>| {
                            ctx.listen::<Message>(
                                ListenerOptions::global(),
                                Listener::observer_sync(|_, _| Ok(())),
                            )
                            .unwrap();
                            sender
                                .lock()
                                .unwrap()
                                .take()
                                .unwrap()
                                .send(ctx.fiber().unwrap())
                                .unwrap();
                            async {
                                futures_util::future::pending::<()>().await;
                                Ok::<_, Infallible>(())
                            }
                        },
                    ),
                    (),
                )
                .unwrap(),
            )
            .await
    });
    let loading = receive.await.unwrap();
    assert!(root.event_listeners().is_empty());
    loading.dispose().await.unwrap();
    let _ = mount.await;
    owner.dispose().await.unwrap();
    assert!(local.event_listeners().is_empty());
}
