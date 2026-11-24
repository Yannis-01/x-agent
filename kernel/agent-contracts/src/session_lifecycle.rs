//! 手动归档与恢复的可信事务契约。

use std::fmt;

#[derive(Clone, Copy)]
pub enum SessionChange {
    Archive,
    Restore,
}

#[derive(Clone, Copy)]
pub struct SessionCommand<'a> {
    pub session_id: &'a str,
    pub owner_id: Option<&'a str>,
    pub request_id: &'a str,
    pub idempotency_key: &'a str,
    pub expected_version: i64,
    pub change: SessionChange,
}

pub struct SessionTransition {
    pub state: &'static str,
    pub state_version: i64,
    pub committed_at: Option<String>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SessionLifecycleError {
    NotFound,
    Conflict,
    Busy,
    Unavailable,
}

impl fmt::Display for SessionLifecycleError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::NotFound => "session not found",
            Self::Conflict => "session scope, version, or lifecycle command conflicts",
            Self::Busy => "session lifecycle write is temporarily busy",
            Self::Unavailable => "session lifecycle storage is unavailable",
        })
    }
}

impl std::error::Error for SessionLifecycleError {}

/// 同一事务确认主体、版本、执行槽和幂等，再提交状态变化和领域事实。
pub trait SessionLifecycleStore: Send + Sync {
    fn change(
        &self,
        command: SessionCommand<'_>,
    ) -> Result<SessionTransition, SessionLifecycleError>;
}
