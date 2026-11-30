//! Generation-owned tasks. Registration precedes the first poll of user code.
use super::PluginRunContext;
use crate::wait_graph::{WaitEdge, WaitNode};
use crate::{EffectHandle, GenerationClosed, lifecycle::in_fiber};
use std::{
    future::Future,
    sync::{Arc, OnceLock},
};
use tokio::sync::{oneshot, watch};

#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum TaskError {
    #[error("task was cancelled")]
    Cancelled,
    #[error("task panicked")]
    Panicked,
    #[error("task executor stopped")]
    ExecutorStopped,
    #[error("task wait would form a cycle")]
    RecursiveWait,
}

type Completion<T> = Option<Result<Arc<T>, TaskError>>;

pub struct TaskHandle<T> {
    completion: watch::Receiver<Completion<T>>,
    effect: EffectHandle,
    token: Arc<()>,
}

impl<T> Clone for TaskHandle<T> {
    fn clone(&self) -> Self {
        Self {
            completion: self.completion.clone(),
            effect: self.effect.clone(),
            token: self.token.clone(),
        }
    }
}

impl<T> TaskHandle<T> {
    pub async fn join(&self) -> Result<Arc<T>, TaskError> {
        if crate::execution::contains_node(WaitNode::Task(Arc::as_ptr(&self.token) as usize)) {
            return Err(TaskError::RecursiveWait);
        }
        let mut receiver = self.completion.clone();
        let wait = WaitEdge::enter(
            WaitNode::current(),
            WaitNode::Task(Arc::as_ptr(&self.token) as usize),
        )
        .map_err(|_| TaskError::RecursiveWait)?;
        wait.until(async {
            let result = receiver
                .wait_for(Option::is_some)
                .await
                .map_err(|_| TaskError::ExecutorStopped)?;
            result.as_ref().expect("completion predicate").clone()
        })
        .await
        .map_err(|_| TaskError::RecursiveWait)?
    }

    pub fn is_finished(&self) -> bool {
        self.completion.borrow().is_some() || self.completion.has_changed().is_err()
    }

    pub async fn dispose(&self) -> Result<(), crate::CleanupFailure> {
        self.effect.dispose().await
    }
}

impl PluginRunContext {
    pub fn spawn_task<Fut, T>(&self, future: Fut) -> Result<TaskHandle<T>, GenerationClosed>
    where
        Fut: Future<Output = T> + Send + 'static,
        T: Send + Sync + 'static,
    {
        let executor = &self.context.inner.executor;
        let (start, started) = oneshot::channel::<()>();
        let owner = self.id;
        let cancellation = self.cancellation();
        let token = Arc::new(());
        let running_token = token.clone();
        let task = executor.spawn(in_fiber(owner, async move {
            if started.await.is_err() {
                return None;
            }
            crate::execution::in_node(
                WaitNode::Task(Arc::as_ptr(&running_token) as usize),
                async {
                    tokio::select! {
                        biased;
                        _ = cancellation.cancelled() => None,
                        value = future => Some(value),
                    }
                },
            )
            .await
        }));
        let abort = task.abort_handle();
        let (completed, completion) = watch::channel::<Completion<T>>(None);
        let registered = Arc::new(OnceLock::<EffectHandle>::new());
        let finished = registered.clone();
        executor.spawn(async move {
            let result = match task.await {
                Ok(Some(value)) => Ok(Arc::new(value)),
                Ok(None) => Err(TaskError::Cancelled),
                Err(error) if error.is_panic() => {
                    crate::panic_boundary::discard(error.into_panic());
                    Err(TaskError::Panicked)
                }
                Err(_) => Err(TaskError::Cancelled),
            };
            completed.send_replace(Some(result));
            if let Some(effect) = finished.get() {
                let _ = effect.dispose().await;
            }
        });
        let stop = abort.clone();
        let mut drained = completion.clone();
        let closing_token = token.clone();
        let effect = self.defer("task", move || async move {
            let _wait = WaitEdge::mandatory(
                WaitNode::current(),
                WaitNode::Task(Arc::as_ptr(&closing_token) as usize),
            );
            stop.abort();
            let _ = drained
                .wait_for(Option::is_some)
                .await
                .map_err(|_| TaskError::ExecutorStopped)?;
            Ok::<_, TaskError>(())
        });
        match effect {
            Ok(effect) => {
                let task_token = token.clone();
                let effect = effect.reject_wait(move || {
                    crate::execution::contains_node(WaitNode::Task(
                        Arc::as_ptr(&task_token) as usize
                    ))
                });
                let _ = registered.set(effect.clone());
                let _ = start.send(());
                Ok(TaskHandle {
                    completion,
                    effect,
                    token,
                })
            }
            Err(error) => {
                abort.abort();
                drop(start);
                Err(error)
            }
        }
    }
}
