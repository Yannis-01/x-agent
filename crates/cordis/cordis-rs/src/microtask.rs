//! One FIFO job queue per runtime. A Tokio wake makes a job runnable; it does
//! not choose which Cordis continuation runs next. No framework lock is held
//! while polling or dropping user futures.
use futures_util::{
    future::BoxFuture,
    task::{ArcWake, waker_ref},
};
use std::{
    collections::BTreeMap,
    future::{Future, poll_fn},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
    },
    task::{Context, Poll},
};
use tokio::sync::{Notify, mpsc, oneshot};

#[derive(Clone)]
pub(crate) struct Microtasks(Arc<Queue>);
struct Queue {
    commands: mpsc::UnboundedSender<Command>,
    polling: AtomicUsize,
}
enum Command {
    Register(Arc<Job>),
    Poll(Arc<Job>),
    Done(u64),
    Nudge,
}
struct Job {
    id: u64,
    queue: Arc<Queue>,
    future: Mutex<Option<BoxFuture<'static, ()>>>,
    polling: AtomicBool,
    queued: AtomicBool,
    notified: AtomicBool,
    done: AtomicBool,
    completion: Arc<Completion>,
}
#[derive(Default)]
struct Completion {
    finished: AtomicBool,
    changed: Notify,
}
impl Completion {
    fn finish(&self) {
        self.finished.store(true, Ordering::Release);
        self.changed.notify_waiters();
    }
    async fn wait(&self) {
        loop {
            let changed = self.changed.notified();
            tokio::pin!(changed);
            changed.as_mut().enable();
            if self.finished.load(Ordering::Acquire) {
                return;
            }
            changed.await;
        }
    }
}
#[derive(Clone)]
pub(crate) struct Abort(Arc<Job>);
impl Abort {
    pub(crate) fn cancel(&self) {
        self.0.cancel();
    }
    pub(crate) async fn wait(&self) {
        self.0.completion.wait().await;
    }
}
pub(crate) struct Turn(Arc<Queue>);
impl Drop for Turn {
    fn drop(&mut self) {
        if self.0.polling.fetch_sub(1, Ordering::AcqRel) == 1 {
            let _ = self.0.commands.send(Command::Nudge);
        }
    }
}
impl ArcWake for Job {
    fn wake_by_ref(job: &Arc<Self>) {
        job.schedule();
    }
}
impl Job {
    fn schedule(self: &Arc<Self>) {
        self.notified.store(true, Ordering::Release);
        if !self.done.load(Ordering::Acquire) && !self.queued.swap(true, Ordering::AcqRel) {
            let _ = self.queue.commands.send(Command::Poll(self.clone()));
        }
    }
    fn poll(self: &Arc<Self>) {
        self.queued.store(false, Ordering::Release);
        if self.done.load(Ordering::Acquire) || self.polling.swap(true, Ordering::AcqRel) {
            return;
        }
        self.notified.store(false, Ordering::Release);
        let future = self.future.lock().unwrap().take();
        if let Some(mut future) = future {
            let _turn = Microtasks(self.queue.clone()).enter();
            let waker = waker_ref(self);
            let outcome = crate::panic_boundary::run(|| {
                future.as_mut().poll(&mut Context::from_waker(&waker))
            });
            let mut remaining = Some(future);
            if matches!(outcome, Ok(Poll::Pending)) {
                let mut slot = self.future.lock().unwrap();
                if !self.done.load(Ordering::Acquire) {
                    *slot = remaining.take();
                }
            }
            if let Some(future) = remaining {
                self.done.store(true, Ordering::Release);
                let _ = crate::panic_boundary::run(|| drop(future));
                self.completion.finish();
                let _ = self.queue.commands.send(Command::Done(self.id));
            }
        }
        self.polling.store(false, Ordering::Release);
        if self.notified.load(Ordering::Acquire) {
            self.schedule();
        }
    }
    fn cancel(&self) {
        self.done.store(true, Ordering::Release);
        let future = self.future.lock().unwrap().take();
        if let Some(future) = future {
            let _ = crate::panic_boundary::run(|| drop(future));
            self.completion.finish();
        }
        let _ = self.queue.commands.send(Command::Done(self.id));
    }
}
struct Driver {
    jobs: BTreeMap<u64, Arc<Job>>,
    receive: mpsc::UnboundedReceiver<Command>,
}
impl Drop for Driver {
    fn drop(&mut self) {
        self.receive.close();
        for job in self.jobs.values() {
            job.cancel();
        }
        while let Ok(command) = self.receive.try_recv() {
            if let Command::Register(job) | Command::Poll(job) = command {
                job.cancel();
            }
        }
    }
}
#[derive(Debug, thiserror::Error)]
#[error("Cordis microtask executor stopped")]
pub(crate) struct Stopped;

impl Microtasks {
    pub(crate) fn new(executor: tokio::runtime::Handle) -> Self {
        let (send, receive) = mpsc::unbounded_channel();
        let queue = Arc::new(Queue {
            commands: send,
            polling: AtomicUsize::new(0),
        });
        let weak = Arc::downgrade(&queue);
        // Construct the owner before spawning: the executor may drop its
        // future without ever polling it, with Register commands still queued.
        let mut driver = Driver {
            jobs: BTreeMap::new(),
            receive,
        };
        executor.spawn(async move {
            let mut ready = std::collections::VecDeque::new();
            loop {
                let Some(command) = driver.receive.recv().await else {
                    break;
                };
                match command {
                    Command::Register(job) => {
                        driver.jobs.insert(job.id, job);
                    }
                    Command::Poll(job) => ready.push_back(job),
                    Command::Done(id) => {
                        driver.jobs.remove(&id);
                    }
                    Command::Nudge => {}
                }
                if weak
                    .upgrade()
                    .is_some_and(|queue| queue.polling.load(Ordering::Acquire) == 0)
                    && let Some(job) = ready.pop_front()
                {
                    job.poll();
                    // Let already-queued reaction jobs keep FIFO precedence.
                    if !ready.is_empty()
                        && let Some(queue) = weak.upgrade()
                    {
                        let _ = queue.commands.send(Command::Nudge);
                    }
                }
            }
        });
        Self(queue)
    }
    pub(crate) fn enter(&self) -> Turn {
        self.0.polling.fetch_add(1, Ordering::AcqRel);
        Turn(self.0.clone())
    }
    pub(crate) fn start<F: Future + Send + 'static>(
        &self,
        future: F,
    ) -> (BoxFuture<'static, Result<F::Output, Stopped>>, Abort)
    where
        F::Output: Send + 'static,
    {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let id = NEXT
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |id| id.checked_add(1))
            .expect("microtask identity exhausted");
        let (send, receive) = oneshot::channel();
        let completion = Arc::new(Completion::default());
        let job = Arc::new(Job {
            id,
            queue: self.0.clone(),
            future: Mutex::new(Some(Box::pin(async move {
                let _ = send.send(future.await);
            }))),
            polling: AtomicBool::new(false),
            queued: AtomicBool::new(false),
            notified: AtomicBool::new(false),
            done: AtomicBool::new(false),
            completion: completion.clone(),
        });
        let _turn = self.enter();
        let registered = self.0.commands.send(Command::Register(job.clone())).is_ok();
        job.poll();
        if !registered {
            job.cancel();
        }
        let abort = Abort(job);
        let mut receive = receive;
        let mut waited = false;
        let mut cached = None;
        let result = poll_fn(move |cx| {
            if let Some(value) = cached.take() {
                return Poll::Ready(value);
            }
            match std::pin::Pin::new(&mut receive).poll(cx) {
                Poll::Pending => {
                    waited = true;
                    Poll::Pending
                }
                Poll::Ready(value) => {
                    let value = value.map_err(|_| Stopped);
                    if waited {
                        Poll::Ready(value)
                    } else {
                        waited = true;
                        cached = Some(value);
                        cx.waker().wake_by_ref();
                        Poll::Pending
                    }
                }
            }
        });
        let wait = async move {
            let result = result.await;
            completion.wait().await;
            result
        };
        (Box::pin(wait), abort)
    }
}

/// The logical await boundary is always a reaction job, including Ready values.
pub(crate) async fn checkpoint() {
    let mut queued = false;
    poll_fn(move |cx| {
        if queued {
            Poll::Ready(())
        } else {
            queued = true;
            cx.waker().wake_by_ref();
            Poll::Pending
        }
    })
    .await
}

pub(crate) async fn scoped<T>(future: impl Future<Output = T>, abort: Abort) -> T {
    struct CancelOnDrop(Option<Abort>);
    impl Drop for CancelOnDrop {
        fn drop(&mut self) {
            if let Some(abort) = self.0.take() {
                abort.cancel();
            }
        }
    }
    let mut guard = CancelOnDrop(Some(abort));
    let result = future.await;
    guard.0.take();
    result
}

#[cfg(test)]
#[path = "../tests/unit/microtask.rs"]
mod tests;
