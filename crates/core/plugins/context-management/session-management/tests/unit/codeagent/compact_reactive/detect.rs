//! `is_context_limit_error` 的单元测试：续推询问携带的错误是否为上下文超限。

use super::*;
use agent_runtime_contracts::execution_and_scheduling::{ErrorPhase, LoopError, LoopErrorReason};
use core_contracts::TurnId;

fn error(reason: LoopErrorReason) -> LoopError {
    LoopError {
        turn_id: Some(TurnId::new("t1")),
        phase: ErrorPhase::ModelRequest,
        reason,
        message: "model request failed".to_owned(),
        retryable: false,
    }
}

/// UT for 超限识别：错误原因为上下文超限时返回 true。
///
/// # Brief
/// 以 `ContextLimitExceeded` 调用 `is_context_limit_error`，断言结果为 `true`。
#[test]
fn detects_context_limit_exceeded_reason() {
    assert!(is_context_limit_error(Some(&error(
        LoopErrorReason::ContextLimitExceeded
    ))));
}

/// UT for 超限识别：其他错误原因都返回 false。
///
/// # Brief
/// 分别以 `HandlerFailed`、`Transient`、`InvalidRequest`、`Cancelled` 调用
/// `is_context_limit_error`，断言每种原因都返回 `false`。
#[test]
fn rejects_other_error_reasons() {
    for reason in [
        LoopErrorReason::HandlerFailed,
        LoopErrorReason::Transient,
        LoopErrorReason::InvalidRequest,
        LoopErrorReason::Cancelled,
    ] {
        assert!(
            !is_context_limit_error(Some(&error(reason))),
            "{reason:?} must not be treated as a context limit error"
        );
    }
}

/// UT for 超限识别：错误为空时返回 false。
///
/// # Brief
/// 以 `None` 调用 `is_context_limit_error`，断言结果为 `false`。
#[test]
fn rejects_missing_error() {
    assert!(!is_context_limit_error(None));
}
