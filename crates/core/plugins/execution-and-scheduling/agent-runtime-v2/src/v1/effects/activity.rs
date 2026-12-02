//! 跟踪实际写入任务的寿命，包括被取消后仍在阻塞调用中的任务。

use core_contracts::ErrorCategory;
use std::{
    io,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{sync::Notify, time::timeout};

#[derive(Default)]
pub(crate) struct DispatchActivity {
    state: Mutex<ActivityState>,
    finished: Notify,
}

#[derive(Default)]
struct ActivityState {
    closed: bool,
    active: usize,
}

pub(super) struct DispatchLease(Arc<DispatchActivity>);

impl DispatchActivity {
    /// 在创建阻塞任务前登记。关闭后不得留下未受排空约束的新工作。
    pub(super) fn admit(self: &Arc<Self>) -> Result<DispatchLease, ErrorCategory> {
        let mut state = self.state.lock().map_err(|_| ErrorCategory::Unavailable)?;
        if state.closed {
            return Err(ErrorCategory::Cancelled);
        }
        state.active += 1;
        Ok(DispatchLease(self.clone()))
    }

    pub(super) async fn close_and_drain(&self, allowance: Duration) -> io::Result<()> {
        self.state
            .lock()
            .map_err(|_| io::Error::other("artifact activity unavailable"))?
            .closed = true;
        timeout(allowance, self.wait_idle()).await.map_err(|_| {
            io::Error::new(io::ErrorKind::TimedOut, "artifact dispatch did not drain")
        })?
    }

    async fn wait_idle(&self) -> io::Result<()> {
        loop {
            let finished = self.finished.notified();
            tokio::pin!(finished);
            // 先注册等待，再查询计数，避免遗漏最后一个任务的退场通知。
            finished.as_mut().enable();
            let active = self
                .state
                .lock()
                .map_err(|_| io::Error::other("artifact activity unavailable"))?
                .active;
            if active == 0 {
                return Ok(());
            }
            finished.await;
        }
    }
}

impl Drop for DispatchLease {
    fn drop(&mut self) {
        let mut state = self
            .0
            .state
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        state.active -= 1;
        if state.active == 0 {
            self.0.finished.notify_waiters();
        }
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/v1/effects/activity/tests.rs"]
mod tests;
