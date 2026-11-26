//! 已发布配置的只读变化快照。
use super::RateLimit;
use std::time::Instant;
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

impl RateLimitActivation {
    pub fn new(revision: u64, at: Instant, limit: RateLimit) -> Self {
        Self {
            revision,
            at,
            limit,
        }
    }
    pub fn revision(&self) -> u64 {
        self.revision
    }
}
