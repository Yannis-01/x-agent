//! 调度续期结果归并到续期契约；HTTP 语义由审批插件按契约变体映射。

use super::*;
use crate::mock_runtime::application::AppError;
use authorization_and_approval_contracts::RuntimeApprovalStoreError as Outcome;
use codeagent_plugin_session_management::storage::StorageError;

#[test]
fn renewal_outcomes_follow_the_contract_matrix() {
    let cases: Vec<(TurnRunnerError, Outcome)> = vec![
        (TurnRunnerError::KernelUnavailable, Outcome::Unavailable),
        (TurnRunnerError::NotActive, Outcome::StateConflict),
        (TurnRunnerError::AlreadyClaimed, Outcome::StateConflict),
        (TurnRunnerError::ContextMismatch, Outcome::StateConflict),
        (TurnRunnerError::Shutdown, Outcome::OutcomeUnknown),
        (
            TurnRunnerError::CheckpointStorage(Outcome::WriteContention),
            Outcome::WriteContention,
        ),
        (
            TurnRunnerError::Storage(StorageError::NotFound("turn".into())),
            Outcome::NotFound,
        ),
        (
            TurnRunnerError::Storage(StorageError::TurnConflict),
            Outcome::StateConflict,
        ),
        (
            TurnRunnerError::Storage(StorageError::DuplicateIdempotency),
            Outcome::IdempotencyConflict,
        ),
        (
            TurnRunnerError::Persistence(TurnPersistenceError::Storage(
                StorageError::SessionRecoveryRequired,
            )),
            Outcome::SessionRecoveryRequired,
        ),
        (
            TurnRunnerError::Persistence(TurnPersistenceError::Storage(
                StorageError::WriteContention,
            )),
            Outcome::WriteContention,
        ),
        // 存储不可用无法证明续期未写入，按结果未知处理。
        (
            TurnRunnerError::Storage(StorageError::Poisoned),
            Outcome::OutcomeUnknown,
        ),
        (
            TurnRunnerError::Persistence(TurnPersistenceError::Application(
                AppError::UnknownSession,
            )),
            Outcome::StateConflict,
        ),
    ];
    for (error, expected) in cases {
        assert_eq!(Outcome::from(error), expected);
    }
}
