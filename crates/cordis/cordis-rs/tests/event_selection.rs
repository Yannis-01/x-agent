use cordis_rs::{
    Event, EventRouting, Listener, ListenerOptions, PluginRunContext, PreparedPlugin, Runtime,
    SelectionError, sdk::FunctionPlugin,
};
use std::{
    convert::Infallible,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};
struct Signal;
impl Event for Signal {
    const NAME: &'static str = "selection.signal";
    type Args = ();
    type Output = ();
}
#[tokio::test]
async fn metadata_filter_is_reentrant_and_preserves_once_and_retirement() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let count = Arc::new(AtomicUsize::new(0));
    let output = count.clone();
    let plugin = FunctionPlugin::new("selection", move |scope: PluginRunContext, _: Arc<()>| {
        let output = output.clone();
        async move {
            for options in [
                ListenerOptions::global(),
                ListenerOptions::global().once().priority(7),
            ] {
                let output = output.clone();
                scope
                    .on::<Signal>(
                        Listener::observer_sync(move |_, ()| {
                            output.fetch_add(1, Ordering::SeqCst);
                            Ok(())
                        })
                        .options(options),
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
    let all = root.select::<Signal>(EventRouting::GlobalOnly).unwrap();
    assert_eq!(all.listeners().len(), 2);
    let selected = all
        .filter(|info| {
            assert_eq!(root.registry().len(), 1);
            assert_eq!(
                root.select::<Signal>(EventRouting::GlobalOnly)
                    .unwrap()
                    .len(),
                2
            );
            assert_eq!(info.owner(), Some(fiber.id()));
            info.is_once() && info.priority() == 7 && info.event_scope().is_none()
        })
        .unwrap();
    let (a, b) = tokio::join!(
        selected.clone().notify_serial(()),
        selected.notify_serial(())
    );
    a.unwrap();
    b.unwrap();
    assert_eq!(count.load(Ordering::SeqCst), 1);
    let retained = all.filter(|_| true).unwrap();
    fiber.dispose().await.unwrap();
    retained.notify_serial(()).await.unwrap();
    assert_eq!(count.load(Ordering::SeqCst), 1);
}
#[tokio::test]
async fn a_panicking_selector_cannot_poison_the_runtime() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let fiber = root
        .spawn(
            PreparedPlugin::prepare(
                FunctionPlugin::new(
                    "filter-panic",
                    |scope: PluginRunContext, _: Arc<()>| async move {
                        scope
                            .on::<Signal>(
                                Listener::observer_sync(|_, ()| Ok(()))
                                    .options(ListenerOptions::global()),
                            )
                            .unwrap();
                        Ok::<_, Infallible>(())
                    },
                ),
                (),
            )
            .unwrap(),
        )
        .await
        .unwrap();
    let selected = root.select::<Signal>(EventRouting::GlobalOnly).unwrap();
    assert!(matches!(
        selected.filter(|_| panic!("selector")),
        Err(SelectionError::PredicatePanicked)
    ));
    root.notify_serial::<Signal>(EventRouting::GlobalOnly, ())
        .await
        .unwrap();
    fiber.dispose().await.unwrap();
}
