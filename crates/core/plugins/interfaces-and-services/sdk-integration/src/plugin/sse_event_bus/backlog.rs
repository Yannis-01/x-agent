//! per-session 子积压区：快速回放缓存 + 公平淘汰。
//!
//! 积压区是"快速回放缓存"而非回放根——防丢靠持久化层兜底；
//! 淘汰只是缓存失效，被淘汰的事件仍可从持久化窗口回放。

use core_contracts::sse_event::{NO_SESSION_BUCKET, ServerEvent};
use std::{
    collections::{HashMap, VecDeque},
    sync::{
        RwLock, RwLockReadGuard, RwLockWriteGuard,
        atomic::{AtomicU64, Ordering},
    },
};

/// 积压区未覆盖请求游标：需要降级查询持久化层。
#[derive(Debug)]
pub(crate) struct BacklogMiss;

/// per-session 子积压区。
pub(crate) struct SessionBacklogs {
    buckets: RwLock<HashMap<String, VecDeque<ServerEvent>>>,
    max_total: usize,
    per_session_max: usize,
    /// 已淘汰事件的最大 sequence。用于证明缓存不能覆盖某个游标之后的区间。
    evicted_through: AtomicU64,
}

impl SessionBacklogs {
    pub(crate) fn new(max_total: usize, per_session_max: usize) -> Self {
        Self {
            buckets: RwLock::new(HashMap::new()),
            max_total: max_total.max(1),
            per_session_max: per_session_max.max(1),
            evicted_through: AtomicU64::new(0),
        }
    }

    /// 当前积压总量。
    pub(crate) fn total(&self) -> usize {
        Self::sum(&read(&self.buckets))
    }

    pub(crate) fn remove_session(&self, session: &str) {
        if let Some(events) = write(&self.buckets).remove(session) {
            for event in events {
                self.note_eviction(event.sequence);
            }
        }
    }

    /// 追加事件：先保证单会话配额，再保证全局总量（从最胖会话淘汰最旧）。
    pub(crate) fn push(&self, event: ServerEvent) {
        let key = event
            .session_id
            .clone()
            .unwrap_or_else(|| NO_SESSION_BUCKET.to_owned());
        let mut buckets = write(&self.buckets);
        let bucket = buckets.entry(key).or_default();
        // 单会话保底配额：高频会话只挤兑自己的旧游标。
        if bucket.len() >= self.per_session_max {
            if let Some(evicted) = bucket.pop_front() {
                self.note_eviction(evicted.sequence);
            }
        }
        bucket.push_back(event);
        // 全局总量上限：从最胖会话淘汰最旧，保证 20:1 的多窗口共存。
        let mut excess = Self::sum(&buckets).saturating_sub(self.max_total);
        while excess > 0 {
            let fattest = buckets
                .iter()
                .filter(|(_, bucket)| !bucket.is_empty())
                .max_by_key(|(_, bucket)| bucket.len())
                .map(|(key, _)| key.clone());
            let Some(key) = fattest else {
                break;
            };
            match buckets.get_mut(&key).and_then(VecDeque::pop_front) {
                Some(evicted) => {
                    self.note_eviction(evicted.sequence);
                    excess -= 1;
                }
                None => break,
            }
            // 桶清空后移除键：会话键不能随进程生命周期无限累积。
            if buckets.get(&key).is_some_and(VecDeque::is_empty) {
                buckets.remove(&key);
            }
        }
    }

    /// 回放全局游标之后的全部事件。
    ///
    /// 覆盖判定要求游标可确认，且游标之后没有已淘汰的事件。
    /// 积压区为空或存在缺口时返回 `BacklogMiss`，由调用方降级查持久化层。
    pub(crate) fn replay_after(&self, cursor: u64) -> Result<Vec<ServerEvent>, BacklogMiss> {
        let buckets = read(&self.buckets);
        let mut has_cursor = false;
        let mut max_sequence = 0;
        let mut events: Vec<ServerEvent> = Vec::new();
        for bucket in buckets.values() {
            for event in bucket {
                if event.sequence == cursor {
                    has_cursor = true;
                }
                if event.sequence > cursor {
                    events.push(event.clone());
                }
                max_sequence = max_sequence.max(event.sequence);
            }
        }
        let empty = buckets.values().all(VecDeque::is_empty);
        let covered = cursor != 0
            && self.evicted_through.load(Ordering::Acquire) <= cursor
            && (has_cursor || (!empty && max_sequence <= cursor));
        if covered {
            events.sort_by_key(|event| event.sequence);
            Ok(events)
        } else {
            Err(BacklogMiss)
        }
    }

    /// 回放指定会话在游标之后的事件；覆盖判定与全局回放一致。
    pub(crate) fn replay_session_after(
        &self,
        session_id: &str,
        cursor: u64,
    ) -> Result<Vec<ServerEvent>, BacklogMiss> {
        let buckets = read(&self.buckets);
        let key = if session_id == NO_SESSION_BUCKET {
            NO_SESSION_BUCKET.to_owned()
        } else {
            session_id.to_owned()
        };
        let Some(bucket) = buckets.get(&key) else {
            return Err(BacklogMiss);
        };
        let has_cursor = bucket.iter().any(|event| event.sequence == cursor);
        let max_sequence = bucket.iter().map(|event| event.sequence).max().unwrap_or(0);
        let covered = cursor != 0
            && self.evicted_through.load(Ordering::Acquire) <= cursor
            && (has_cursor || (!bucket.is_empty() && max_sequence <= cursor));
        if covered {
            let mut events: Vec<ServerEvent> = bucket
                .iter()
                .filter(|event| event.sequence > cursor)
                .cloned()
                .collect();
            events.sort_by_key(|event| event.sequence);
            Ok(events)
        } else {
            Err(BacklogMiss)
        }
    }

    fn sum(buckets: &HashMap<String, VecDeque<ServerEvent>>) -> usize {
        buckets.values().map(VecDeque::len).sum()
    }

    fn note_eviction(&self, sequence: u64) {
        self.evicted_through.fetch_max(sequence, Ordering::AcqRel);
    }
}

/// 锁中毒时恢复数据继续服务：积压区是缓存，不是权威数据。
fn read<T>(guard: &RwLock<T>) -> RwLockReadGuard<'_, T> {
    guard.read().unwrap_or_else(|error| error.into_inner())
}

fn write<T>(guard: &RwLock<T>) -> RwLockWriteGuard<'_, T> {
    guard.write().unwrap_or_else(|error| error.into_inner())
}
