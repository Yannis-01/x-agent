//! 内存环形缓冲：满时丢最旧，快照按时间正序浅拷贝。

use crate::events::PerfEvent;
use std::collections::VecDeque;

#[cfg(test)]
#[path = "../tests/unit/ring/tests.rs"]
mod tests;

/// 按容量淘汰最旧事件的环形缓冲。事件按推入顺序（时间正序）保留。
#[derive(Debug)]
pub(crate) struct RingBuffer {
    events: VecDeque<PerfEvent>,
    capacity: usize,
}

impl RingBuffer {
    /// 构造指定容量的缓冲；容量至少为 1。
    pub(crate) fn new(capacity: usize) -> Self {
        Self {
            events: VecDeque::new(),
            capacity: capacity.max(1),
        }
    }

    /// 推入一条事件；超过容量时丢弃最旧的一条。
    pub(crate) fn push(&mut self, event: PerfEvent) {
        if self.events.len() == self.capacity {
            self.events.pop_front();
        }
        self.events.push_back(event);
    }

    /// 浅拷贝快照，按时间正序。
    pub(crate) fn snapshot(&self) -> Vec<PerfEvent> {
        self.events.iter().cloned().collect()
    }
}
