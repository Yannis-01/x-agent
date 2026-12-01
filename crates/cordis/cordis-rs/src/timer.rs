//! Disposable timer operations in the caller's apply generation.
use crate::{GenerationClosed, PluginRunContext, TaskError, TaskHandle};
use std::{
    collections::VecDeque,
    future::Future,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    sync::{Notify, watch},
    time::{Instant, MissedTickBehavior},
};

#[derive(Clone)]
pub struct Timer {
    context: PluginRunContext,
}

#[derive(Debug, thiserror::Error)]
pub enum TimerError {
    #[error(transparent)]
    Closed(#[from] GenerationClosed),
    #[error(transparent)]
    Task(#[from] TaskError),
    #[error("interval duration must be positive")]
    InvalidInterval,
    #[error("timer deadline cannot be represented")]
    InvalidDuration,
}

impl PluginRunContext {
    pub fn timer(&self) -> Timer {
        Timer {
            context: self.clone(),
        }
    }
}

impl Timer {
    pub fn timeout<F, Fut>(
        &self,
        delay: Duration,
        callback: F,
    ) -> Result<TaskHandle<()>, TimerError>
    where
        F: FnOnce() -> Fut + Send + 'static,
        Fut: Future<Output = ()> + Send + 'static,
    {
        let deadline = Instant::now()
            .checked_add(delay)
            .ok_or(TimerError::InvalidDuration)?;
        Ok(self.context.spawn_task(async move {
            tokio::time::sleep_until(deadline).await;
            callback().await;
        })?)
    }

    pub async fn sleep(&self, delay: Duration) -> Result<(), TimerError> {
        let task = self.timeout(delay, || async {})?;
        task.join().await?;
        task.dispose()
            .await
            .map_err(|_| TaskError::ExecutorStopped)?;
        Ok(())
    }

    pub fn interval<F, Fut>(
        &self,
        delay: Duration,
        mut callback: F,
    ) -> Result<TaskHandle<()>, TimerError>
    where
        F: FnMut() -> Fut + Send + 'static,
        Fut: Future<Output = ()> + Send + 'static,
    {
        if delay.is_zero() {
            return Err(TimerError::InvalidInterval);
        }
        let first = Instant::now()
            .checked_add(delay)
            .ok_or(TimerError::InvalidDuration)?;
        Ok(self.context.spawn_task(async move {
            let mut interval = tokio::time::interval_at(first, delay);
            interval.set_missed_tick_behavior(MissedTickBehavior::Skip);
            loop {
                interval.tick().await;
                callback().await;
            }
        })?)
    }

    pub fn interval_stream(&self, delay: Duration) -> Result<Interval, TimerError> {
        let (sender, ticks) = watch::channel(0_u64);
        let task = self.interval(delay, move || {
            sender.send_modify(|tick| *tick = tick.wrapping_add(1));
            std::future::ready(())
        })?;
        Ok(Interval { ticks, task })
    }

    pub fn debounce<T, F, Fut>(
        &self,
        delay: Duration,
        callback: F,
    ) -> Result<Scheduled<T>, TimerError>
    where
        T: Clone + Send + Sync + 'static,
        F: Fn(T) -> Fut + Send + 'static,
        Fut: Future<Output = ()> + Send + 'static,
    {
        self.schedule(delay, callback, false, false)
    }

    pub fn throttle<T, F, Fut>(
        &self,
        delay: Duration,
        no_trailing: bool,
        callback: F,
    ) -> Result<Scheduled<T>, TimerError>
    where
        T: Clone + Send + Sync + 'static,
        F: Fn(T) -> Fut + Send + 'static,
        Fut: Future<Output = ()> + Send + 'static,
    {
        self.schedule(delay, callback, true, no_trailing)
    }

    fn schedule<T, F, Fut>(
        &self,
        delay: Duration,
        callback: F,
        throttle: bool,
        no_trailing: bool,
    ) -> Result<Scheduled<T>, TimerError>
    where
        T: Clone + Send + Sync + 'static,
        F: Fn(T) -> Fut + Send + 'static,
        Fut: Future<Output = ()> + Send + 'static,
    {
        Instant::now()
            .checked_add(delay)
            .ok_or(TimerError::InvalidDuration)?;
        let state = Arc::new(ScheduleState::<T> {
            pending: Mutex::new(Pending {
                leading: VecDeque::new(),
                trailing: None,
                deadline: None,
                next_leading: None,
                closed: false,
            }),
            changed: Notify::new(),
        });
        let worker = state.clone();
        let guard = ScheduleGuard(worker.clone());
        let task = self.context.spawn_task(async move {
            let _guard = guard;
            loop {
                let changed = worker.changed.notified();
                tokio::pin!(changed);
                changed.as_mut().enable();
                let (args, deadline) = {
                    let mut pending = worker.pending.lock().expect("timer state");
                    let args = pending.leading.pop_front().or_else(|| {
                        if pending
                            .deadline
                            .is_some_and(|deadline| deadline <= Instant::now())
                        {
                            pending.deadline = None;
                            if throttle {
                                pending.next_leading = Instant::now().checked_add(delay);
                            }
                            pending.trailing.take()
                        } else {
                            None
                        }
                    });
                    (args, pending.deadline)
                };
                if let Some(args) = args {
                    callback((*args).clone()).await;
                    continue;
                }
                if let Some(deadline) = deadline {
                    tokio::select! {
                        _ = &mut changed => {},
                        _ = tokio::time::sleep_until(deadline) => {},
                    }
                } else {
                    changed.await;
                }
            }
        })?;
        Ok(Scheduled {
            state,
            task,
            delay,
            throttle,
            no_trailing,
            cancellation: self.context.cancellation(),
        })
    }
}

pub struct Interval {
    ticks: watch::Receiver<u64>,
    task: TaskHandle<()>,
}

impl Interval {
    /// Wait for the next tick; elapsed ticks are deliberately not queued.
    pub async fn tick(&mut self) -> Result<(), TaskError> {
        self.ticks.borrow_and_update();
        self.ticks.changed().await.map_err(|_| TaskError::Cancelled)
    }
    pub async fn dispose(&self) -> Result<(), crate::CleanupFailure> {
        self.task.dispose().await
    }
}

pub struct Scheduled<T> {
    state: Arc<ScheduleState<T>>,
    task: TaskHandle<()>,
    delay: Duration,
    throttle: bool,
    no_trailing: bool,
    cancellation: crate::GenerationCancellation,
}

struct Pending<T> {
    leading: VecDeque<Arc<T>>,
    trailing: Option<Arc<T>>,
    deadline: Option<Instant>,
    next_leading: Option<Instant>,
    closed: bool,
}

struct ScheduleState<T> {
    pending: Mutex<Pending<T>>,
    changed: Notify,
}

struct ScheduleGuard<T>(Arc<ScheduleState<T>>);
impl<T> Drop for ScheduleGuard<T> {
    fn drop(&mut self) {
        let discarded = {
            let mut pending = self.0.pending.lock().expect("timer state");
            pending.closed = true;
            (
                std::mem::take(&mut pending.leading),
                pending.trailing.take(),
            )
        };
        drop(discarded);
    }
}

impl<T> Scheduled<T> {
    pub fn call(&self, args: T) -> bool {
        if self.task.is_finished() || self.cancellation.is_sealed() {
            return false;
        }
        let now = Instant::now();
        let Some(next_deadline) = now.checked_add(self.delay) else {
            return false;
        };
        let args = Arc::new(args);
        let discarded = {
            let mut pending = self.state.pending.lock().expect("timer state");
            if pending.closed {
                return false;
            }
            if self.throttle && pending.next_leading.is_none_or(|deadline| deadline <= now) {
                // A slow callback must not erase the previous window's
                // already-due trailing call when a new window starts.
                if let Some(trailing) = pending.trailing.take() {
                    pending.leading.push_back(trailing);
                }
                pending.leading.push_back(args);
                pending.next_leading = Some(next_deadline);
                pending.deadline = None;
                None
            } else if self.throttle && self.no_trailing {
                Some(args)
            } else {
                pending.deadline = Some(if self.throttle {
                    pending.next_leading.expect("leading call")
                } else {
                    next_deadline
                });
                pending.trailing.replace(args)
            }
        };
        // Argument destructors may run arbitrary user code; never run them under the state lock.
        drop(discarded);
        self.state.changed.notify_one();
        true
    }
    pub async fn dispose(&self) -> Result<(), crate::CleanupFailure> {
        self.task.dispose().await
    }
}
