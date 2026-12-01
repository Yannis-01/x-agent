//! 精确 Worker 进程的停止信号和收束证明。观察者不拥有进程生命周期。

use std::{
    io,
    sync::{Arc, Mutex, Weak},
};
use tokio::sync::{oneshot, watch};

pub(crate) struct StopSignal(Mutex<Option<oneshot::Sender<()>>>);

impl StopSignal {
    pub(crate) fn new(signal: oneshot::Sender<()>) -> Self {
        Self(Mutex::new(Some(signal)))
    }

    pub(crate) fn request(&self) {
        if let Some(signal) = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
        {
            let _ = signal.send(());
        }
    }
}

pub(crate) type Completion = Option<Result<(), io::ErrorKind>>;

pub(crate) struct TerminationReport {
    complete: watch::Sender<Completion>,
    outcome: Result<(), io::ErrorKind>,
}

impl TerminationReport {
    pub(crate) fn new(complete: watch::Sender<Completion>) -> Self {
        Self {
            complete,
            outcome: Err(io::ErrorKind::Other),
        }
    }

    pub(crate) fn record_release(&mut self, result: &io::Result<()>) {
        self.outcome = result.as_ref().map(|_| ()).map_err(io::Error::kind);
    }
}

impl Drop for TerminationReport {
    fn drop(&mut self) {
        self.complete.send_replace(Some(self.outcome));
    }
}

/// 可独立请求停止并等待 IPC 关闭及进程回收，不转移原有监督任务的所有权。
#[derive(Clone)]
pub struct WorkerTermination {
    stop: Weak<StopSignal>,
    complete: watch::Receiver<Completion>,
}

impl WorkerTermination {
    pub(crate) fn new(stop: &Arc<StopSignal>, complete: watch::Receiver<Completion>) -> Self {
        Self {
            stop: Arc::downgrade(stop),
            complete,
        }
    }

    pub fn request(&self) {
        if let Some(stop) = self.stop.upgrade() {
            stop.request();
        }
    }

    #[cfg(test)]
    fn is_complete(&self) -> bool {
        self.complete.borrow().is_some()
    }

    /// 只有监督器确认所有资源已收束时才允许清除停止证据。
    pub fn stopped_cleanly(&self) -> bool {
        matches!(*self.complete.borrow(), Some(Ok(())))
    }

    pub async fn wait(&self) -> io::Result<()> {
        let result = *self
            .complete
            .clone()
            .wait_for(|state| state.is_some())
            .await
            .map_err(io::Error::other)?;
        result
            .expect("completion was observed")
            .map_err(|kind| io::Error::new(kind, "Worker supervision did not complete cleanly"))
    }
}

#[cfg(test)]
#[path = "../../tests/unit/executor/worker_termination/tests.rs"]
mod tests;
