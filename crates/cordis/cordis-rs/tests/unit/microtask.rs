use super::Microtasks;
use std::{
    future::Future,
    pin::Pin,
    sync::{
        Arc, Barrier, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    task::{Context, Poll, Waker},
    time::Duration,
};
use tokio::sync::Notify;

struct Shared {
    waker: Mutex<Option<Waker>>,
    polls: AtomicUsize,
    drops: AtomicUsize,
    entered: Notify,
    release: Barrier,
    dropped: Notify,
}
struct Held(Arc<Shared>);
impl Future for Held {
    type Output = ();
    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
        *self.0.waker.lock().unwrap() = Some(cx.waker().clone());
        if self.0.polls.fetch_add(1, Ordering::SeqCst) != 0 {
            self.0.entered.notify_one();
            self.0.release.wait();
        }
        Poll::Pending
    }
}
impl Drop for Held {
    fn drop(&mut self) {
        self.0.drops.fetch_add(1, Ordering::SeqCst);
        self.0.dropped.notify_one();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cancellation_during_poll_drops_the_pending_future_once_and_keeps_queue_live() {
    let queue = Microtasks::new(tokio::runtime::Handle::current());
    for _ in 0..32 {
        let shared = Arc::new(Shared {
            waker: Mutex::new(None),
            polls: AtomicUsize::new(0),
            drops: AtomicUsize::new(0),
            entered: Notify::new(),
            release: Barrier::new(2),
            dropped: Notify::new(),
        });
        let (wait, abort) = queue.start(Held(shared.clone()));
        let wake = shared.waker.lock().unwrap().take().unwrap();
        wake.wake();
        tokio::time::timeout(Duration::from_secs(10), shared.entered.notified())
            .await
            .unwrap();
        abort.cancel();
        // The driver owns the future outside its slot lock while poll is active.
        shared.release.wait();
        tokio::time::timeout(Duration::from_secs(10), shared.dropped.notified())
            .await
            .unwrap();
        assert!(wait.await.is_err());
        assert_eq!(shared.drops.load(Ordering::SeqCst), 1);
        shared.waker.lock().unwrap().take();
        let (live, _) = queue.start(async { 7 });
        assert_eq!(live.await.unwrap(), 7);
    }
}
