//! 独立于客户端连接的写入接纳和停机排空。

use tokio::sync::watch;

#[derive(Clone, Copy, Default, Eq, PartialEq)]
pub(crate) struct WriteEpoch(u64);

#[derive(Default)]
struct WriteState {
    closed: bool,
    paused: bool,
    epoch: WriteEpoch,
    admitted: usize,
}

#[derive(Clone)]
pub(in crate::service) struct DetachedWrites(watch::Sender<WriteState>);

impl Default for DetachedWrites {
    fn default() -> Self {
        Self(watch::channel(WriteState::default()).0)
    }
}

/// 命令持有此凭证直到持久事务完成，即使客户端在等待回执时断开。
pub(crate) struct DetachedWritePermit(watch::Sender<WriteState>);

impl DetachedWrites {
    pub(in crate::service) fn admit(&self) -> Option<DetachedWritePermit> {
        self.admit_matching(|_| true)
    }

    /// 自动任务等待同一维护闸门恢复，关停时放弃还未领到的批次。
    pub(in crate::service) async fn wait_admit(
        &self,
        stop: &mut watch::Receiver<bool>,
    ) -> Option<DetachedWritePermit> {
        let stopped =
            |signal: &watch::Receiver<bool>| *signal.borrow() || signal.has_changed().is_err();
        let mut updates = self.0.subscribe();
        loop {
            if stopped(stop) || updates.borrow().closed {
                return None;
            }
            if let Some(permit) = self.admit() {
                return (!stopped(stop)).then_some(permit);
            }
            tokio::select! {
                biased;
                _ = stop.wait_for(|stopped| *stopped) => return None,
                changed = updates.changed() => changed.ok()?,
            }
        }
    }

    pub(super) fn body_epoch(&self) -> Option<WriteEpoch> {
        let state = self.0.borrow();
        (!state.closed && !state.paused).then_some(state.epoch)
    }

    pub(in crate::service) fn paused_epoch(&self) -> Option<WriteEpoch> {
        let state = self.0.borrow();
        (!state.closed && state.paused).then_some(state.epoch)
    }

    pub(super) fn admit_at(&self, epoch: WriteEpoch) -> Option<DetachedWritePermit> {
        // 比较正文的接纳代次和登记写事务使用同一状态锁。
        self.admit_matching(|state| state.epoch == epoch)
    }

    fn admit_matching(
        &self,
        matches: impl FnOnce(&WriteState) -> bool,
    ) -> Option<DetachedWritePermit> {
        self.0
            .send_if_modified(|state| {
                if state.closed || state.paused || !matches(state) {
                    return false;
                }
                state.admitted += 1;
                true
            })
            .then(|| DetachedWritePermit(self.0.clone()))
    }

    pub(super) async fn close_and_drain(&self) {
        // 关闭接纳和登记写入使用同一状态，停机不会遗漏竞态中的命令。
        self.0.send_modify(|state| state.closed = true);
        self.wait_for_idle().await;
    }

    pub(in crate::service) fn pause(&self) {
        self.0.send_if_modified(|state| {
            if state.closed || state.paused {
                return false;
            }
            state.paused = true;
            // 即使等候方错过整个维护窗口，也不能把旧正文登记到新的接纳代次。
            match state.epoch.0.checked_add(1) {
                Some(next) => state.epoch = WriteEpoch(next),
                None => state.closed = true,
            }
            true
        });
    }

    pub(in crate::service) fn resume(&self) {
        self.0.send_modify(|state| state.paused = false);
    }

    pub(super) fn is_paused(&self) -> bool {
        self.0.borrow().paused
    }

    pub(super) async fn wait_until_paused(&self, epoch: WriteEpoch) {
        let mut writes = self.0.subscribe();
        let _ = writes
            .wait_for(|state| state.paused || state.closed || state.epoch != epoch)
            .await;
    }

    pub(in crate::service) async fn wait_for_idle(&self) {
        let mut writes = self.0.subscribe();
        let _ = writes.wait_for(|state| state.admitted == 0).await;
    }
}

impl Drop for DetachedWritePermit {
    fn drop(&mut self) {
        self.0.send_modify(|state| state.admitted -= 1);
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/service/access/detached_writes/tests.rs"]
mod tests;
