//! 应用层错误和共享错误分类映射。

use crate::KernelError;
use crate::{ErrorCategory, SessionId, TurnId, TurnState};

/// 应用层统一错误，传输层据此映射 HTTP 和事件错误对象。
#[derive(Debug, Eq, PartialEq)]
pub enum AppError {
    QueueFull,
    InvalidRequest,
    UnknownSession,
    UnknownTurn,
    VersionConflict { expected: i64, actual: i64 },
    IdempotencyConflict,
    InvalidState(TurnState),
    Kernel(KernelError),
}

impl From<KernelError> for AppError {
    fn from(value: KernelError) -> Self {
        Self::Kernel(value)
    }
}

impl AppError {
    /// 把应用层失败转换为共享的传输错误类别。
    pub fn category(&self) -> ErrorCategory {
        match self {
            Self::QueueFull => ErrorCategory::QueueFull,
            Self::InvalidRequest => ErrorCategory::Validation,
            Self::UnknownSession | Self::UnknownTurn => ErrorCategory::NotFound,
            Self::VersionConflict { .. } | Self::IdempotencyConflict => ErrorCategory::Conflict,
            Self::InvalidState(_) => ErrorCategory::Conflict,
            Self::Kernel(error) => error.category(),
        }
    }
}

/// 单个 Session 允许接纳的活动 Turn 加排队 Turn 总数上限。
pub const SESSION_QUEUE_LIMIT: usize = 8;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TurnSnapshot {
    pub turn_id: TurnId,
    pub session_id: SessionId,
    pub state: TurnState,
    pub state_version: i64,
}

/// 应用层计算的状态和版本迁移，存储层据此进行原子比较和更新。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TurnTransition {
    pub before: TurnSnapshot,
    pub after: TurnSnapshot,
}
