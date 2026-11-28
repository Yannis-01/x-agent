use super::EventStore;
use crate::{
    Event, EventRouting, Listener, ListenerOptions, PluginRunContext, PreparedPlugin, Runtime,
    event::{AnyDispatchPolicy, AnyListenerPolicy},
    sdk::FunctionPlugin,
};
use std::{
    convert::Infallible,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
};

struct Probe;
impl Event for Probe {
    const NAME: &'static str = "private-publication.race";
    type Args = ();
    type Output = ();
}

#[tokio::test]
async fn committing_between_private_and_public_snapshots_never_duplicates_callbacks_or_checks() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let (send, recv) = tokio::sync::oneshot::channel();
    let send = Mutex::new(Some(send));
    let owner = runtime
        .context()
        .spawn(
            PreparedPlugin::prepare(
                FunctionPlugin::new(
                    "policy-owner",
                    move |scope: PluginRunContext, _: Arc<()>| {
                        send.lock().unwrap().take().unwrap().send(scope).ok();
                        async { Ok::<_, Infallible>(()) }
                    },
                ),
                (),
            )
            .unwrap(),
        )
        .await
        .unwrap();
    let scope = recv.await.unwrap();
    let mut store = EventStore::default();
    let root = store.root_event_scope();
    let count = Arc::new(AtomicUsize::new(0));
    let observed = count.clone();
    let ordinary = store
        .prepare::<Probe>(
            0,
            &root,
            None,
            None,
            ListenerOptions::global(),
            &Listener::observer_sync(move |_, ()| {
                observed.fetch_add(1, Ordering::SeqCst);
                Ok(())
            }),
        )
        .unwrap();
    let dispatch = store
        .prepare_any_dispatch_policy(
            0,
            &root,
            owner.id(),
            scope.cancellation(),
            ListenerOptions::global(),
            &AnyDispatchPolicy::new(Ok),
        )
        .unwrap();
    let registration = store
        .prepare_any_listener_policy(
            0,
            &root,
            owner.id(),
            scope.cancellation(),
            ListenerOptions::global(),
            &AnyListenerPolicy::new(Ok),
        )
        .unwrap();
    let old_private = vec![ordinary, dispatch, registration];
    for entry in &old_private {
        entry.make_local();
    }
    assert!(store.publish(old_private.clone()).is_empty());
    store
        .dispatch_with_local::<Probe>(0, EventRouting::GlobalOnly, &old_private)
        .unwrap()
        .notify_serial(())
        .await
        .unwrap();
    assert_eq!(count.load(Ordering::SeqCst), 1);
    assert_eq!(
        store
            .policies::<Probe>(0, &root, &old_private)
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        store
            .dispatch_policies::<Probe>(0, &EventRouting::GlobalOnly, &old_private)
            .unwrap()
            .len(),
        1
    );
    owner.dispose().await.unwrap();
}
