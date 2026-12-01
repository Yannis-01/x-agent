use super::*;
use std::future::Future;
use std::pin::Pin;
use std::task::{Context, Poll};

struct CloneProbe {
    clones: Arc<AtomicUsize>,
    panic_on_first: bool,
}

impl Clone for CloneProbe {
    fn clone(&self) -> Self {
        let previous = self.clones.fetch_add(1, Ordering::SeqCst);
        assert!(!self.panic_on_first || previous != 0, "fixture clone panic");
        Self {
            clones: self.clones.clone(),
            panic_on_first: self.panic_on_first,
        }
    }
}

struct CountingEvent;

impl Event for CountingEvent {
    const NAME: &'static str = "clones";
    type Args = CloneProbe;
    type Output = ();
}

#[tokio::test]
async fn notification_does_not_clone_payload_for_ineligible_or_consumed_occurrences() {
    let mut store = EventStore::default();
    let scope = store.root_event_scope();
    let responder = stage(
        &mut store,
        &scope,
        ListenerOptions::global(),
        Listener::<CountingEvent>::responder(|_, _| async { panic!("not an observer") }),
    );
    let observer = stage(
        &mut store,
        &scope,
        ListenerOptions::global().once(),
        Listener::<CountingEvent>::observer(|_, _| async { Ok(()) }),
    );
    publish(&mut store, vec![responder, observer]);
    let clones = Arc::new(AtomicUsize::new(0));
    let payload = || CloneProbe {
        clones: clones.clone(),
        panic_on_first: false,
    };
    store
        .dispatch::<CountingEvent>(EventRouting::GlobalOnly)
        .unwrap()
        .notify_serial(payload())
        .await
        .unwrap();
    store
        .dispatch::<CountingEvent>(EventRouting::GlobalOnly)
        .unwrap()
        .emit_parallel(payload())
        .await
        .unwrap();
    assert_eq!(clones.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn notification_isolates_payload_clone_panic_in_ordered_and_parallel_dispatch() {
    let mut store = EventStore::default();
    let scope = store.root_event_scope();
    let seen = Arc::new(AtomicUsize::new(0));
    for priority in [1, 2] {
        let listener = stage(
            &mut store,
            &scope,
            ListenerOptions::global().priority(priority),
            Listener::<CountingEvent>::observer({
                let seen = seen.clone();
                move |_, _| {
                    seen.fetch_add(priority as usize, Ordering::SeqCst);
                    async { Ok(()) }
                }
            }),
        );
        publish(&mut store, vec![listener]);
    }
    for parallel in [false, true] {
        let dispatch = store
            .dispatch::<CountingEvent>(EventRouting::GlobalOnly)
            .unwrap();
        let payload = CloneProbe {
            clones: Arc::new(AtomicUsize::new(0)),
            panic_on_first: true,
        };
        let error = if parallel {
            dispatch.emit_parallel(payload).await
        } else {
            dispatch.notify_serial(payload).await
        }
        .unwrap_err();
        assert!(matches!(error, DispatchError::Callbacks(failures) if failures.len() == 1));
    }
    assert_eq!(seen.load(Ordering::SeqCst), 2);
}

struct PanicOnDrop;

impl Drop for PanicOnDrop {
    fn drop(&mut self) {
        panic!("fixture drop panic");
    }
}

#[tokio::test]
async fn destructor_of_caught_panic_payload_cannot_abort_other_observers() {
    let mut store = EventStore::default();
    let scope = store.root_event_scope();
    let first = stage(
        &mut store,
        &scope,
        ListenerOptions::global(),
        Listener::<Value>::observer(|_, _| async { std::panic::panic_any(PanicOnDrop) }),
    );
    let seen = Arc::new(AtomicUsize::new(0));
    let second = stage(
        &mut store,
        &scope,
        ListenerOptions::global(),
        Listener::<Value>::observer({
            let seen = seen.clone();
            move |_, _| {
                seen.fetch_add(1, Ordering::SeqCst);
                async { Ok(()) }
            }
        }),
    );
    publish(&mut store, vec![first, second]);
    let result = store
        .dispatch::<Value>(EventRouting::GlobalOnly)
        .unwrap()
        .notify_serial(0)
        .await;
    assert!(matches!(result, Err(DispatchError::Callbacks(failures)) if failures.len() == 1));
    assert_eq!(seen.load(Ordering::SeqCst), 1);
}

struct DropPanickingFuture {
    entered: Arc<Notify>,
    _drop: PanicOnDrop,
}

impl Future for DropPanickingFuture {
    type Output = Result<(), CallbackError>;

    fn poll(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Self::Output> {
        self.entered.notify_one();
        Poll::Pending
    }
}

#[tokio::test]
async fn cancelling_notification_releases_callback_claim_if_callback_destructor_panics() {
    let mut store = EventStore::default();
    let scope = store.root_event_scope();
    let entered = Arc::new(Notify::new());
    let listener = stage(
        &mut store,
        &scope,
        ListenerOptions::global(),
        Listener::<Value>::observer({
            let entered = entered.clone();
            move |_, _| DropPanickingFuture {
                entered: entered.clone(),
                _drop: PanicOnDrop,
            }
        }),
    );
    let occurrence = listener.occurrence();
    publish(&mut store, vec![listener]);
    let dispatch = store.dispatch::<Value>(EventRouting::GlobalOnly).unwrap();
    let pending = tokio::spawn(dispatch.notify_serial(0));
    entered.notified().await;
    pending.abort();
    assert!(pending.await.unwrap_err().is_cancelled());
    store.withdraw(&occurrence).unwrap().drain().await;
}

struct DropMarker(Arc<AtomicUsize>);

impl Drop for DropMarker {
    fn drop(&mut self) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
}

#[tokio::test]
async fn stale_dispatch_snapshot_does_not_extend_retired_callback_capture_lifetime() {
    let mut store = EventStore::default();
    let scope = store.root_event_scope();
    let drops = Arc::new(AtomicUsize::new(0));
    let capture = DropMarker(drops.clone());
    let listener = stage(
        &mut store,
        &scope,
        ListenerOptions::global(),
        Listener::<Value>::observer(move |_, _| {
            let _capture = &capture;
            async { panic!("withdrawn callback must remain invisible") }
        }),
    );
    let occurrence = listener.occurrence();
    publish(&mut store, vec![listener]);

    let dispatch = store.dispatch::<Value>(EventRouting::GlobalOnly).unwrap();
    store.withdraw(&occurrence).unwrap().drain().await;
    assert_eq!(drops.load(Ordering::SeqCst), 1);
    dispatch.notify_serial(0).await.unwrap();
}
