//! SQLite 转接类型化 Turn 生命周期契约，所有写入沿用既有事务门禁。

use crate::storage::{SqliteStore, StorageError, TurnControl, TurnVersion, TurnWrite};
use core_contracts::{
    DurableTurnTransition, DurableTurnVersion, PublicModelError, TurnControlCommand,
    TurnControlKind, TurnControlReceipt, TurnLifecycleError, TurnLifecycleErrorKind,
    TurnLifecycleStore, TurnState,
};

#[cfg(test)]
#[path = "../../tests/unit/storage/turn_lifecycle/tests.rs"]
mod tests;

impl TurnLifecycleStore for SqliteStore {
    fn pending_external_invocation(
        &self,
        turn_id: &str,
        version: i64,
    ) -> Result<bool, TurnLifecycleError> {
        SqliteStore::pending_external_invocation(self, turn_id, version).map_err(map_error)
    }

    fn find_control(
        &self,
        command: TurnControlCommand<'_>,
    ) -> Result<Option<TurnControlReceipt>, TurnLifecycleError> {
        self.find_turn_control(&command.into())
            .map_err(map_error)?
            .map(|receipt| {
                let state = TurnState::from_persisted_name(&receipt.state)
                    .ok_or_else(|| TurnLifecycleError::new(TurnLifecycleErrorKind::Unavailable))?;
                Ok(TurnControlReceipt {
                    turn_id: receipt.turn_id,
                    session_id: receipt.session_id,
                    state,
                    state_version: receipt.state_version,
                })
            })
            .transpose()
    }

    fn commit_control(
        &self,
        command: TurnControlCommand<'_>,
        transition: DurableTurnTransition<'_>,
        promotion: Option<DurableTurnTransition<'_>>,
    ) -> Result<(), TurnLifecycleError> {
        self.commit_turn_control(
            &command.into(),
            transition.into(),
            promotion.map(Into::into),
        )
        .map_err(map_error)
    }

    fn commit_completion(
        &self,
        transition: DurableTurnTransition<'_>,
        promotion: Option<DurableTurnTransition<'_>>,
        output_json: Option<&str>,
    ) -> Result<(), TurnLifecycleError> {
        self.commit_turn_completion(transition.into(), promotion.map(Into::into), output_json)
            .map_err(map_error)
    }

    fn commit_runtime_transition(
        &self,
        transition: DurableTurnTransition<'_>,
        promotion: Option<DurableTurnTransition<'_>>,
    ) -> Result<(), TurnLifecycleError> {
        if transition.after.state == TurnState::Reconcile && promotion.is_none() {
            self.commit_invocation_reconcile(transition.into())
        } else {
            self.commit_runtime_turn_state(transition.into(), promotion.map(Into::into))
        }
        .map_err(map_error)
    }

    fn commit_model_failure(
        &self,
        transition: DurableTurnTransition<'_>,
        promotion: Option<DurableTurnTransition<'_>>,
        error: PublicModelError,
    ) -> Result<(), TurnLifecycleError> {
        self.commit_runtime_turn_with_model_error(
            transition.into(),
            promotion.map(Into::into),
            error,
        )
        .map_err(map_error)
    }
}

impl<'a> From<TurnControlCommand<'a>> for TurnControl<'a> {
    fn from(value: TurnControlCommand<'a>) -> Self {
        let (command, reason) = match value.kind {
            TurnControlKind::Cancel { reason } => ("cancel", Some(reason)),
            TurnControlKind::Resume => ("resume", None),
        };
        Self {
            turn_id: value.turn_id,
            request_id: value.request_id,
            idempotency_key: value.idempotency_key,
            command,
            reason,
            expected_version: value.expected_version,
        }
    }
}

impl From<DurableTurnVersion> for TurnVersion<'static> {
    fn from(value: DurableTurnVersion) -> Self {
        Self {
            state: value.state.as_persisted_name(),
            version: value.version,
        }
    }
}

impl<'a> From<DurableTurnTransition<'a>> for TurnWrite<'a> {
    fn from(value: DurableTurnTransition<'a>) -> Self {
        Self {
            turn_id: value.turn_id,
            session_id: value.session_id,
            before: value.before.into(),
            after: value.after.into(),
        }
    }
}

fn map_error(error: StorageError) -> TurnLifecycleError {
    let kind = match error {
        StorageError::DuplicateIdempotency => TurnLifecycleErrorKind::IdempotencyConflict,
        StorageError::TurnConflict => TurnLifecycleErrorKind::StateConflict,
        StorageError::SessionRecoveryRequired => TurnLifecycleErrorKind::SessionRecoveryRequired,
        StorageError::WriteContention => TurnLifecycleErrorKind::WriteContention,
        _ => TurnLifecycleErrorKind::Unavailable,
    };
    TurnLifecycleError::with_source(kind, error)
}
