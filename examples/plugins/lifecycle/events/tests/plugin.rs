use super::*;
use cordis_rs::sdk::PropertyContextExt as _;
use cordis_rs::{Listener, ListenerOptions, PluginRunContext, sdk::FunctionPlugin};
#[tokio::test]
async fn tick_source_preserves_global_only_routing_and_awaits_async_listeners() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let global = Arc::new(AtomicUsize::new(0));
    let local = Arc::new(AtomicUsize::new(0));
    let provider = root.plugin(EventsPlugin, global.clone()).await.unwrap();
    let (send, receive) = tokio::sync::oneshot::channel();
    let send = std::sync::Mutex::new(Some(send));
    let count = local.clone();
    let owner = root
        .plugin(
            FunctionPlugin::new("local-tick", move |ctx: PluginRunContext, _: Arc<()>| {
                let count = count.clone();
                ctx.on(Listener::<Tick>::observer_sync(move |_, value| {
                    count.fetch_add(value, Ordering::SeqCst);
                    Ok(())
                })
                .options(ListenerOptions::default()))
                    .unwrap();
                assert!(send.lock().unwrap().take().unwrap().send(ctx).is_ok());
                async { Ok::<_, std::convert::Infallible>(()) }
            }),
            (),
        )
        .await
        .unwrap();
    let local_view = receive.await.unwrap();
    root.reflect()
        .get::<TickSource>(cordis_rs::ServiceVisibility::Published)
        .unwrap()
        .unwrap()
        .emit(local_view.context(), 4)
        .await
        .unwrap();
    assert_eq!(global.load(Ordering::SeqCst), 4);
    assert_eq!(local.load(Ordering::SeqCst), 0);
    provider.dispose().await.unwrap();
    owner.dispose().await.unwrap();
    root.parallel::<Tick>(1).await.unwrap();
    assert_eq!(global.load(Ordering::SeqCst), 4);
}
