use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicU32, Ordering},
};

tokio::task_local! {
    static OPENING: Arc<RetryBudget>;
}

/// 一次逻辑调用内，外层重新打开流和内层参数回退、Hook 重发共用同一份余额。
pub struct RetryBudget {
    limit: u32,
    remaining: AtomicU32,
    visible: AtomicBool,
}

impl RetryBudget {
    pub fn new(retries: u32) -> Arc<Self> {
        Arc::new(Self {
            limit: retries,
            remaining: AtomicU32::new(retries),
            visible: AtomicBool::new(false),
        })
    }

    /// 只在同步构造适配器流时传递句柄，异步轮询和 Hook 发起的其他调用不继承。
    pub fn open<T>(self: &Arc<Self>, f: impl FnOnce() -> T) -> T {
        OPENING.sync_scope(self.clone(), f)
    }

    pub fn current() -> Option<Arc<Self>> {
        OPENING.try_with(Arc::clone).ok()
    }

    pub fn remaining(&self) -> u32 {
        self.remaining.load(Ordering::Relaxed)
    }

    pub fn attempt(&self) -> u32 {
        (self.limit - self.remaining()).saturating_add(1)
    }

    pub fn take_retry(&self) -> bool {
        let left = self.remaining();
        left > 0
            && self
                .remaining
                .compare_exchange(left, left - 1, Ordering::Relaxed, Ordering::Relaxed)
                .is_ok()
    }

    /// 内核映射可能省略推理分片，外层依然不能重放。
    pub fn mark_visible(&self) {
        self.visible.store(true, Ordering::Relaxed);
    }

    pub fn can_replay(&self) -> bool {
        self.remaining() > 0 && !self.visible.load(Ordering::Relaxed)
    }
}
