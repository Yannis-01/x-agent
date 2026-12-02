//! 将原单调时限映射到可持久化时间，避免重启后重新领取时间预算。

use serde::{Deserialize, Serialize};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use super::CheckpointError;

#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CheckpointTime {
    issued_at: Duration,
    expires_at: Duration,
}

impl CheckpointTime {
    pub(super) fn expiry_seconds(self) -> u64 {
        self.expires_at.as_secs()
    }

    pub(crate) fn capture(deadline: Instant) -> Option<Self> {
        let issued_at = SystemTime::now().duration_since(UNIX_EPOCH).ok()?;
        let remaining = deadline.saturating_duration_since(Instant::now());
        Some(Self {
            issued_at,
            expires_at: issued_at.checked_add(remaining)?,
        })
    }

    pub(crate) fn restrict(self, deadline: Instant) -> Option<Self> {
        let current = Self::capture(deadline)?;
        if current.issued_at < self.issued_at {
            return None;
        }
        Some(Self {
            issued_at: self.issued_at,
            expires_at: self.expires_at.min(current.expires_at),
        })
    }

    pub(crate) fn restore(self, max_duration: Duration) -> Result<Instant, CheckpointError> {
        let monotonic_now = Instant::now();
        let wall_now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|_| CheckpointError::Timing)?;
        self.restore_at(monotonic_now, wall_now, max_duration)
    }

    fn restore_at(
        self,
        monotonic_now: Instant,
        wall_now: Duration,
        max_duration: Duration,
    ) -> Result<Instant, CheckpointError> {
        if wall_now < self.issued_at
            || self
                .expires_at
                .checked_sub(self.issued_at)
                .is_none_or(|total| total > max_duration)
        {
            return Err(CheckpointError::Timing);
        }
        let remaining = self
            .expires_at
            .checked_sub(wall_now)
            .filter(|duration| !duration.is_zero())
            .ok_or(CheckpointError::Expired)?;
        monotonic_now
            .checked_add(remaining)
            .ok_or(CheckpointError::Timing)
    }
}

#[cfg(test)]
#[path = "../../../../../tests/unit/v1/agent_loop/execution/state/checkpoint_time/tests.rs"]
mod tests;
