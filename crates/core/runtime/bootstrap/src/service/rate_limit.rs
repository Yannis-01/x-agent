//! 单用户回环入口写请求的令牌桶。

#[cfg(test)]
use codeagent_plugin_configuration_and_feature_flags::PublishedProfile;
use codeagent_plugin_configuration_and_feature_flags::{
    ProfileService, PublishedRateLimits, RateLimit,
};
use std::{
    io,
    sync::Arc,
    time::{Duration, Instant},
};

const TOKEN_UNITS: u128 = 1_000_000_000;

#[derive(Debug, PartialEq, Eq)]
pub(super) enum AdmitError {
    Exhausted(u64),
    ProfileUnavailable,
}

#[derive(Clone)]
enum ProfileBinding {
    Managed(Arc<ProfileService>),
    #[cfg(test)]
    Standalone(PublishedProfile),
}

impl ProfileBinding {
    fn rates(&self, revision: u64) -> Result<PublishedRateLimits, AdmitError> {
        match self {
            Self::Managed(profile) => profile
                .rate_limits_since(revision)
                .ok_or(AdmitError::ProfileUnavailable),
            #[cfg(test)]
            Self::Standalone(profile) => Ok(profile.rate_limits_since(revision)),
        }
    }
}

#[derive(Clone)]
pub(super) struct TokenBucket {
    remaining: u128,
    capacity: u128,
    refill: u128,
    updated: Instant,
    profile: Option<ProfileBinding>,
    revision: u64,
    next_observation: Option<Instant>,
}

impl TokenBucket {
    pub(super) fn new(profile: &RateLimit) -> io::Result<Self> {
        let capacity = u128::from(profile.token_bucket_capacity) * TOKEN_UNITS;
        let refill = u128::from(profile.token_bucket_refill_per_second);
        if capacity == 0 || refill == 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid write rate limit",
            ));
        }
        Ok(Self {
            remaining: capacity,
            capacity,
            refill,
            updated: Instant::now(),
            profile: None,
            revision: 0,
            next_observation: None,
        })
    }

    #[cfg(test)]
    pub(super) fn with_profile(mut self, profile: PublishedProfile) -> Self {
        self.revision = profile.current().revision;
        self.profile = Some(ProfileBinding::Standalone(profile));
        self
    }

    pub(super) fn with_managed_profile(mut self, profile: Arc<ProfileService>) -> io::Result<Self> {
        let snapshot = profile
            .current()
            .ok_or_else(|| io::Error::other("profile service is unavailable"))?;
        self.resize(&snapshot.profile.rate_limit);
        self.revision = snapshot.revision;
        self.profile = Some(ProfileBinding::Managed(profile));
        Ok(self)
    }

    /// 只读启动保留已经配置的限流值，维护请求不依赖已退役的业务 Profile。
    pub(super) fn freeze_profile(&mut self) {
        self.profile = None;
    }

    pub(super) fn admit(&mut self, now: Instant) -> Result<(), AdmitError> {
        let mut now = now.max(self.updated);
        if let Some(profile) = &self.profile {
            let publication = profile.rates(self.revision)?;
            // 若读到请求采样之后发布的配置，此次判断在线性化时刻结算，
            // 新速率始终从实际发布时间开始，不能回填请求采样与发布之间。
            if let Some(published_at) = publication.last_change_at {
                now = now.max(published_at);
            }
            if let Some(changes) = publication.changes {
                for change in changes {
                    // 未收到请求的桶也逐次应用缩容，回滚时不会找回已裁剪的额度。
                    self.accrue(change.at.clamp(self.updated, now));
                    self.resize(&change.limit);
                }
            } else {
                // 长期闲置超过保留窗口时，无法证明旧额度仍有效。
                self.remaining = 0;
                self.updated = now;
                self.resize(&publication.current);
            }
            self.revision = publication.revision;
        }
        self.accrue(now);
        if let Some(rest) = self.remaining.checked_sub(TOKEN_UNITS) {
            self.remaining = rest;
            return Ok(());
        }
        let retry_seconds = (TOKEN_UNITS - self.remaining).div_ceil(self.refill * TOKEN_UNITS);
        Err(AdmitError::Exhausted(retry_seconds as u64))
    }

    fn accrue(&mut self, now: Instant) {
        // 单调时钟和整数额度保留亚秒补充，机器时间校准不会影响限流。
        let elapsed = now.saturating_duration_since(self.updated).as_nanos();
        self.updated = now;
        self.remaining = self
            .remaining
            .saturating_add(elapsed.saturating_mul(self.refill))
            .min(self.capacity);
    }

    pub(super) fn observe_exhaustion(&mut self, retry_after: u64) -> Option<Exhaustion> {
        // 同一已耗尽时段只记录第一个关键拒绝。重试风暴仍逐条返回 429。
        if self
            .next_observation
            .is_some_and(|next| self.updated < next)
        {
            return None;
        }
        self.next_observation = self.updated.checked_add(Duration::from_secs(retry_after));
        Some(Exhaustion {
            capacity: (self.capacity / TOKEN_UNITS) as u64,
            remaining_millitokens: (self.remaining / (TOKEN_UNITS / 1000)) as u64,
            refill_per_second: self.refill as u64,
            retry_after,
        })
    }

    fn resize(&mut self, limit: &RateLimit) {
        self.capacity = u128::from(limit.token_bucket_capacity) * TOKEN_UNITS;
        self.refill = u128::from(limit.token_bucket_refill_per_second);
        self.remaining = self.remaining.min(self.capacity);
    }
}

pub(super) struct Exhaustion {
    pub capacity: u64,
    pub remaining_millitokens: u64,
    pub refill_per_second: u64,
    pub retry_after: u64,
}

#[cfg(test)]
#[path = "../../tests/unit/service/rate_limit/tests.rs"]
mod tests;
