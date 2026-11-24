//! 消费者读取完整已发布快照，既有引用保持不变。

use crate::{ConfigSnapshot, RateLimit};
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
    time::Instant,
};
use tokio::sync::watch;

const MAX_RATE_TRANSITIONS: usize = 64;

#[derive(Clone)]
pub struct PublishedProfile {
    sender: watch::Sender<Arc<ConfigSnapshot>>,
    rates: Arc<Mutex<RateHistory>>,
}

#[derive(Default)]
struct RateHistory {
    compacted_through: u64,
    entries: VecDeque<RateLimitActivation>,
}

#[derive(Clone)]
pub struct RateLimitActivation {
    revision: u64,
    pub at: Instant,
    pub limit: RateLimit,
}

pub struct PublishedRateLimits {
    pub revision: u64,
    pub current: RateLimit,
    pub last_change_at: Option<Instant>,
    /// None 表示所需的早期转换已压缩。消费者需要丢弃无法验证的旧额度。
    pub changes: Option<Vec<RateLimitActivation>>,
}

impl PublishedProfile {
    pub(crate) fn same_source(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.rates, &other.rates)
    }

    pub fn new(snapshot: Arc<ConfigSnapshot>) -> Self {
        Self {
            sender: watch::channel(snapshot).0,
            rates: Arc::new(Mutex::new(RateHistory::default())),
        }
    }

    pub fn current(&self) -> Arc<ConfigSnapshot> {
        Arc::clone(&self.sender.borrow())
    }

    pub fn rate_limits_since(&self, revision: u64) -> PublishedRateLimits {
        let snapshot = self.sender.borrow();
        let rates = self.rates.lock().unwrap_or_else(|error| error.into_inner());
        PublishedRateLimits {
            revision: snapshot.revision,
            current: snapshot.profile.rate_limit.clone(),
            last_change_at: rates.entries.back().map(|entry| entry.at),
            changes: (revision >= rates.compacted_through).then(|| {
                rates
                    .entries
                    .iter()
                    .filter(|entry| entry.revision > revision)
                    .cloned()
                    .collect()
            }),
        }
    }

    pub fn subscribe(&self) -> watch::Receiver<Arc<ConfigSnapshot>> {
        self.sender.subscribe()
    }

    /// 应用层持有写入许可并完成持久事务后，才发布新修订。
    pub fn publish(&self, snapshot: Arc<ConfigSnapshot>) {
        self.sender.send_if_modified(|current| {
            if current.revision >= snapshot.revision {
                return false;
            }
            let missing = current.revision.checked_add(1) != Some(snapshot.revision);
            if missing || current.profile.rate_limit != snapshot.profile.rate_limit {
                let mut rates = self.rates.lock().unwrap_or_else(|error| error.into_inner());
                if missing {
                    rates.compacted_through = snapshot.revision;
                    rates.entries.clear();
                }
                if rates.entries.len() == MAX_RATE_TRANSITIONS {
                    rates.compacted_through =
                        rates.entries.pop_front().expect("full history").revision;
                }
                rates.entries.push_back(RateLimitActivation {
                    revision: snapshot.revision,
                    at: Instant::now(),
                    limit: snapshot.profile.rate_limit.clone(),
                });
            }
            *current = snapshot;
            true
        });
    }
}
