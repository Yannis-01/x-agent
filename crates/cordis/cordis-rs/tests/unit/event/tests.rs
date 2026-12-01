use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};
use tokio::sync::{Barrier, Notify};

#[path = "tests/dispatch_isolation.rs"]
mod dispatch_isolation;

struct Value;

impl Event for Value {
    const NAME: &'static str = "value";
    type Args = usize;
    type Output = usize;
}

struct WrongValue;

impl Event for WrongValue {
    const NAME: &'static str = "value";
    type Args = String;
    type Output = ();
}

fn stage<E: Event>(
    store: &mut EventStore,
    scope: &EventScope,
    options: ListenerOptions,
    listener: Listener<E>,
) -> StagedListener {
    store
        .prepare(0, scope, None, None, options, &listener)
        .unwrap()
}

fn publish(store: &mut EventStore, entries: Vec<StagedListener>) {
    store
        .preflight(&entries.iter().collect::<Vec<_>>())
        .unwrap();
    assert!(store.publish(entries).is_empty());
}

#[tokio::test]
async fn staged_listener_is_invisible_and_foreign_scope_is_rejected() {
    let mut store = EventStore::default();
    let root = store.root_event_scope();
    let count = Arc::new(AtomicUsize::new(0));
    let staged = stage(
        &mut store,
        &root,
        ListenerOptions::global(),
        Listener::<Value>::observer({
            let count = count.clone();
            move |_, value| {
                let count = count.clone();
                async move {
                    count.fetch_add(value, Ordering::SeqCst);
                    Ok(())
                }
            }
        }),
    );
    store
        .dispatch::<Value>(EventRouting::GlobalOnly)
        .unwrap()
        .notify_serial(2)
        .await
        .unwrap();
    assert_eq!(count.load(Ordering::SeqCst), 0);

    publish(&mut store, vec![staged]);
    store
        .dispatch::<Value>(EventRouting::GlobalOnly)
        .unwrap()
        .notify_serial(5)
        .await
        .unwrap();
    assert_eq!(count.load(Ordering::SeqCst), 5);
    assert!(matches!(
        store.dispatch::<Value>(EventRouting::TargetAndAncestors(
            EventStore::default().root_event_scope()
        )),
        Err(DispatchError::ForeignRuntime)
    ));
}

#[tokio::test]
async fn dispatch_orders_reachable_scopes_and_ignores_other_roles() {
    let mut store = EventStore::default();
    let root = store.root_event_scope();
    let target = store.new_child_event_scope(&root).unwrap();
    let sibling = store.new_child_event_scope(&root).unwrap();
    let descendant = store.new_child_event_scope(&target).unwrap();
    let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
    let mut entries = Vec::new();
    for (scope, options, label) in [
        (&root, ListenerOptions::scoped().priority(2), "root"),
        (&target, ListenerOptions::scoped().priority(3), "target"),
        (&target, ListenerOptions::scoped().priority(3), "later"),
        (&sibling, ListenerOptions::scoped().priority(4), "sibling"),
        (
            &descendant,
            ListenerOptions::scoped().priority(4),
            "descendant",
        ),
        (&root, ListenerOptions::global().priority(2), "global"),
    ] {
        entries.push(stage(
            &mut store,
            scope,
            options,
            Listener::<Value>::observer({
                let seen = seen.clone();
                move |_, _| {
                    let seen = seen.clone();
                    async move {
                        seen.lock().unwrap().push(label);
                        Ok(())
                    }
                }
            }),
        ));
    }
    entries.push(stage(
        &mut store,
        &root,
        ListenerOptions::global(),
        Listener::<Value>::responder(|_, _| async move { panic!("will not run") }),
    ));
    publish(&mut store, entries);
    store
        .dispatch::<Value>(EventRouting::TargetAndAncestors(target))
        .unwrap()
        .notify_serial(0)
        .await
        .unwrap();
    assert_eq!(*seen.lock().unwrap(), ["target", "later", "root", "global"]);
    seen.lock().unwrap().clear();
    store
        .dispatch::<Value>(EventRouting::GlobalOnly)
        .unwrap()
        .notify_serial(0)
        .await
        .unwrap();
    assert_eq!(*seen.lock().unwrap(), ["global"]);
}

#[tokio::test]
async fn parallel_once_and_withdrawal_share_exact_claim() {
    let mut store = EventStore::default();
    let scope = store.root_event_scope();
    let started = Arc::new(Notify::new());
    let count = Arc::new(AtomicUsize::new(0));
    let entry = stage(
        &mut store,
        &scope,
        ListenerOptions::global().once(),
        Listener::<Value>::observer({
            let count = count.clone();
            let started = started.clone();
            move |ctx, _| {
                let count = count.clone();
                let started = started.clone();
                async move {
                    count.fetch_add(1, Ordering::SeqCst);
                    started.notify_one();
                    ctx.cancelled().await;
                    Ok(())
                }
            }
        }),
    );
    let occurrence = entry.occurrence();
    publish(&mut store, vec![entry]);
    let dispatch = store.dispatch::<Value>(EventRouting::GlobalOnly).unwrap();
    let competing = store.dispatch::<Value>(EventRouting::GlobalOnly).unwrap();
    let stale = store.dispatch::<Value>(EventRouting::GlobalOnly).unwrap();
    let live = tokio::spawn(dispatch.emit_parallel(1));
    started.notified().await;
    competing.emit_parallel(2).await.unwrap();
    assert_eq!(count.load(Ordering::SeqCst), 1);
    let retired = store.withdraw(&occurrence).unwrap();
    assert!(store.withdraw(&occurrence).is_none());
    stale.notify_serial(3).await.unwrap();
    retired.drain().await;
    live.await.unwrap().unwrap();
    assert_eq!(count.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn parallel_dispatch_polls_every_callback_and_drains_failures() {
    let mut store = EventStore::default();
    let scope = store.root_event_scope();
    let barrier = Arc::new(Barrier::new(2));
    let mut entries = Vec::new();
    for message in ["first", "second"] {
        entries.push(stage(
            &mut store,
            &scope,
            ListenerOptions::global(),
            Listener::<Value>::observer({
                let barrier = barrier.clone();
                move |_, _| {
                    let barrier = barrier.clone();
                    async move {
                        barrier.wait().await;
                        Err(CallbackError::new(message))
                    }
                }
            }),
        ));
    }
    publish(&mut store, entries);
    let result = store
        .dispatch::<Value>(EventRouting::GlobalOnly)
        .unwrap()
        .emit_parallel(0)
        .await;
    let Err(DispatchError::Callbacks(failures)) = result else {
        panic!("failed callbacks should be captured");
    };
    assert_eq!(failures[0].error.to_string(), "first");
    assert_eq!(failures[1].error.to_string(), "second");
}

#[tokio::test]
async fn query_finds_first_response_and_waterfall_wraps_required_tail() {
    let mut store = EventStore::default();
    let scope = store.root_event_scope();
    let mut entries = vec![
        stage(
            &mut store,
            &scope,
            ListenerOptions::global(),
            Listener::<Value>::responder(|_, _| async { Ok(None) }),
        ),
        stage(
            &mut store,
            &scope,
            ListenerOptions::global(),
            Listener::<Value>::responder(|_, n| async move { Ok(Some(n + 2)) }),
        ),
        stage(
            &mut store,
            &scope,
            ListenerOptions::global(),
            Listener::<Value>::responder(|_, _| async { panic!("response already selected") }),
        ),
        stage(
            &mut store,
            &scope,
            ListenerOptions::global(),
            Listener::<Value>::around(|_, n, next| {
                Box::pin(async move { Ok(next.run(n * 2).await? + 1) })
            }),
        ),
        stage(
            &mut store,
            &scope,
            ListenerOptions::global(),
            Listener::<Value>::mapper(|_, n| async move { Ok(n + 3) }),
        ),
    ];
    publish(&mut store, std::mem::take(&mut entries));
    assert_eq!(
        store
            .dispatch::<Value>(EventRouting::GlobalOnly)
            .unwrap()
            .query(10)
            .await
            .unwrap(),
        Some(12)
    );
    assert_eq!(
        store
            .dispatch::<Value>(EventRouting::GlobalOnly)
            .unwrap()
            .waterfall(10, |n| async move { Ok(n * 4) })
            .await
            .unwrap(),
        93
    );
}

#[test]
fn batch_preflight_rejects_conflicting_name_without_publication() {
    let mut store = EventStore::default();
    let scope = store.root_event_scope();
    let first = stage(
        &mut store,
        &scope,
        ListenerOptions::global(),
        Listener::<Value>::observer(|_, _| async { Ok(()) }),
    );
    let wrong = stage(
        &mut store,
        &scope,
        ListenerOptions::global(),
        Listener::<WrongValue>::observer(|_, _| async { Ok(()) }),
    );
    assert!(matches!(
        store.preflight(&[&first, &wrong]),
        Err(DispatchError::EventTypeConflict("value"))
    ));
    publish(&mut store, vec![first]);
    assert!(matches!(
        store.dispatch::<WrongValue>(EventRouting::GlobalOnly),
        Err(DispatchError::EventTypeConflict("value"))
    ));
}

#[tokio::test]
async fn withdrawing_a_staged_listener_cannot_remove_a_later_registration() {
    let mut store = EventStore::default();
    let scope = store.root_event_scope();
    let closed = stage(
        &mut store,
        &scope,
        ListenerOptions::global(),
        Listener::<Value>::observer(|_, _| async { panic!("withdrawn candidate became visible") }),
    );
    let previous = closed.occurrence();
    store.withdraw(&previous).unwrap().drain().await;
    assert_eq!(store.publish(vec![closed]).len(), 1);

    let count = Arc::new(AtomicUsize::new(0));
    let current = stage(
        &mut store,
        &scope,
        ListenerOptions::global(),
        Listener::<Value>::observer({
            let count = count.clone();
            move |_, value| {
                let count = count.clone();
                async move {
                    count.fetch_add(value, Ordering::SeqCst);
                    Ok(())
                }
            }
        }),
    );
    publish(&mut store, vec![current]);
    assert!(store.withdraw(&previous).is_none());
    store
        .dispatch::<Value>(EventRouting::GlobalOnly)
        .unwrap()
        .notify_serial(3)
        .await
        .unwrap();
    assert_eq!(count.load(Ordering::SeqCst), 3);
}

#[tokio::test]
async fn panicking_observer_releases_claim_and_preserves_notification_order() {
    let mut store = EventStore::default();
    let scope = store.root_event_scope();
    let fault = stage(
        &mut store,
        &scope,
        ListenerOptions::global(),
        Listener::<Value>::observer(|_, _| async { panic!("fixture callback") }),
    );
    let registration = fault.occurrence();
    let count = Arc::new(AtomicUsize::new(0));
    let after = stage(
        &mut store,
        &scope,
        ListenerOptions::global(),
        Listener::<Value>::observer({
            let count = count.clone();
            move |_, value| {
                let count = count.clone();
                async move {
                    count.fetch_add(value, Ordering::SeqCst);
                    Ok(())
                }
            }
        }),
    );
    publish(&mut store, vec![fault, after]);
    let result = store
        .dispatch::<Value>(EventRouting::GlobalOnly)
        .unwrap()
        .notify_serial(4)
        .await;
    assert!(matches!(result, Err(DispatchError::Callbacks(failures))
            if failures.len() == 1 && failures[0].error.to_string() == "event callback panicked"));
    store.withdraw(&registration).unwrap().drain().await;
    assert_eq!(count.load(Ordering::SeqCst), 4);
}

#[tokio::test]
async fn nested_callbacks_identify_the_precise_inflight_registrations() {
    let mut store = EventStore::default();
    let scope = store.root_event_scope();
    let listener = || Listener::<Value>::observer(|_, _| async { Ok(()) });
    let first_entry = stage(&mut store, &scope, ListenerOptions::scoped(), listener());
    let second_entry = stage(&mut store, &scope, ListenerOptions::scoped(), listener());
    let (first, second) = (first_entry.occurrence(), second_entry.occurrence());
    publish(&mut store, vec![first_entry, second_entry]);
    assert!(!first.is_invoking());
    first
        .claim(false)
        .unwrap()
        .invoke(async {
            assert!(first.is_invoking());
            assert!(!second.is_invoking());
            second
                .claim(false)
                .unwrap()
                .invoke(async {
                    assert!(first.is_invoking());
                    assert!(second.is_invoking());
                })
                .await;
            assert!(!second.is_invoking());
        })
        .await;
    assert!(!first.is_invoking());
}
