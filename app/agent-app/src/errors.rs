//! 应用层错误和共享错误分类映射。

use agent_contracts::{ErrorCategory, TurnState};
use agent_kernel::KernelError;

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
