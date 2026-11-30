use super::Microtasks;
use std::{
    future::Future,
    pin::Pin,
    sync::{
        Arc, Condvar, Mutex,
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
    release: (Mutex<bool>, Condvar),
    dropped: Notify,
}
struct Held(Arc<Shared>);
impl Future for Held {
    type Output = ();
    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
        *self.0.waker.lock().unwrap() = Some(cx.waker().clone());
        if self.0.polls.fetch_add(1, Ordering::SeqCst) != 0 {
            self.0.entered.notify_one();
            let released = self.0.release.0.lock().unwrap();
            let _ = self
                .0
                .release
                .1
                .wait_timeout_while(released, Duration::from_secs(3), |released| !*released)
                .unwrap();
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
            release: (Mutex::new(false), Condvar::new()),
            dropped: Notify::new(),
        });
        let (wait, abort) = queue.start(Held(shared.clone()));
        let wake = shared.waker.lock().unwrap().take().unwrap();
        wake.wake();
        tokio::time::timeout(Duration::from_secs(10), shared.entered.notified())
            .await
            .unwrap();
        let cancelling = std::time::Instant::now();
        abort.cancel();
        let cancellation_elapsed = cancelling.elapsed();
        // The driver owns the future outside its slot lock while poll is active.
        *shared.release.0.lock().unwrap() = true;
        shared.release.1.notify_all();
        assert!(
            cancellation_elapsed < Duration::from_secs(1),
            "cancel waited for the running poll"
        );
        tokio::time::timeout(Duration::from_secs(10), shared.dropped.notified())
            .await
            .unwrap();
        assert!(
            tokio::time::timeout(Duration::from_secs(3), wait)
                .await
                .unwrap()
                .is_err()
        );
        assert_eq!(shared.drops.load(Ordering::SeqCst), 1);
        shared.waker.lock().unwrap().take();
        let (live, _) = queue.start(async { 7 });
        assert_eq!(
            tokio::time::timeout(Duration::from_secs(3), live)
                .await
                .unwrap()
                .unwrap(),
            7
        );
    }
}

#[tokio::test]
async fn executor_shutdown_cancels_jobs_queued_before_the_driver_is_first_polled() {
    let executor = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    let queue = Microtasks::new(executor.handle().clone());
    let (wait, abort) = queue.start(std::future::pending::<()>());
    executor.shutdown_background();
    assert!(
        tokio::time::timeout(Duration::from_secs(1), wait)
            .await
            .unwrap()
            .is_err()
    );
    tokio::time::timeout(Duration::from_secs(1), abort.wait())
        .await
        .unwrap();
}
