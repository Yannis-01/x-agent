use cordis_rs::{
    Context, Event, Listener, ListenerOptions, PluginRunContext, PreparedPlugin, Runtime,
    sdk::FunctionPlugin,
};
use std::{
    convert::Infallible,
    sync::{Arc, Mutex},
};
struct Message;
impl Event for Message {
    const NAME: &'static str = "view-tree";
    type Args = ();
    type Output = ();
}

#[tokio::test]
async fn views_preserve_exact_derivation_listener_identity_and_generation_provenance() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    assert_eq!(root.view().id(), runtime.context().view().id());
    assert_eq!(root.clone().view().id(), root.view().id());
    assert!(root.view().parent().is_none());
    let extension = Arc::new(7_u32);
    let weak = Arc::downgrade(&extension);
    let derived = root
        .with_extension(extension.clone())
        .with_base_url("file:///plugins/");
    let metadata = derived.view();
    assert_eq!(metadata.depth(), 2);
    assert_eq!(metadata.base_url(), Some("file:///plugins/"));
    assert_eq!(
        metadata.parent().unwrap().parent().unwrap().id(),
        root.view().id()
    );
    assert_ne!(
        derived.with_child_event_scope().view().id(),
        derived.with_child_event_scope().view().id()
    );
    let saved: Arc<Mutex<Vec<Context>>> = Arc::default();
    let out = saved.clone();
    let fiber = derived
        .spawn(
            PreparedPlugin::prepare(
                FunctionPlugin::new("view-owner", move |ctx: PluginRunContext, _: Arc<()>| {
                    let registration = ctx.with_extension(17_u64);
                    registration
                        .listen::<Message>(
                            ListenerOptions::global(),
                            Listener::observer_sync(|_, _| Ok(())),
                        )
                        .unwrap();
                    out.lock().unwrap().push((*ctx).clone());
                    async { Ok::<_, Infallible>(()) }
                }),
                (),
            )
            .unwrap(),
        )
        .await
        .unwrap();
    let before = saved.lock().unwrap()[0].view();
    assert_eq!(before.owner(), Some(fiber.id()));
    let info = root
        .event_listeners()
        .into_iter()
        .find(|r| r.event_name() == Message::NAME)
        .unwrap();
    assert_eq!(
        info.context().unwrap().view().parent().unwrap().id(),
        before.id()
    );
    fiber.restart().await.unwrap();
    assert_ne!(saved.lock().unwrap()[1].view().id(), before.id());
    fiber.dispose().await.unwrap();
    saved.lock().unwrap().clear();
    drop(fiber);
    drop(derived);
    drop(extension);
    drop(root);
    drop(runtime);
    assert!(info.context().is_none());
    drop(info);
    assert!(weak.upgrade().is_none());
    assert_eq!(metadata.depth(), 2);
}
