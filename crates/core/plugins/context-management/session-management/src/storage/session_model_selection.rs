//! 会话模型选择与工作区目录查询的持久授权边界。

use crate::storage::{
    SqliteStore, StorageError, StorageResult, session_create::LOCAL_OWNER,
    session_lifecycle::require_open_session, session_recovery::read_session_recovery,
};
use agent_runtime_contracts::TurnAdmissionScope;
use core_contracts::ModelRef;
use model_access_contracts::{ModelSelectionError, ModelSelectionStore};
use rusqlite::{Connection, OptionalExtension, params};

impl SqliteStore {
    pub fn model_workspace_visible(
        &self,
        scope: TurnAdmissionScope<'_>,
        workspace_id: Option<&str>,
        directory: Option<&str>,
    ) -> StorageResult<bool> {
        if workspace_id.is_none() && directory.is_none() {
            return Ok(true);
        }
        self.with_read_connection(|db| {
            Ok(db.query_row(
                "SELECT EXISTS(SELECT 1 FROM workspaces
                 WHERE (?1 IS NULL OR owner_id = ?1)
                   AND (?2 IS NULL OR workspace_id = ?2)
                   AND (?3 IS NULL OR root_path = ?3))",
                params![owner(scope), workspace_id, directory],
                |row| row.get(0),
            )?)
        })
    }

    pub fn read_session_model_selection(
        &self,
        session_id: &str,
        scope: TurnAdmissionScope<'_>,
    ) -> StorageResult<Option<ModelRef>> {
        self.with_read_transaction(|db| {
            require_visible_session(db, session_id, scope)?;
            read_selection(db, session_id)
        })
    }

    pub fn write_session_model_selection(
        &self,
        session_id: &str,
        scope: TurnAdmissionScope<'_>,
        model: &ModelRef,
    ) -> StorageResult<()> {
        self.with_immediate_write_transaction(|db| {
            self.check_turn_schema(db)?;
            require_visible_session(db, session_id, scope)?;
            require_open_session(db, session_id)?;
            if read_session_recovery(db, session_id)?.is_some_and(|recovery| recovery.is_isolated())
            {
                return Err(StorageError::SessionRecoveryRequired);
            }
            save_selection(db, session_id, model)
        })
    }
}

impl ModelSelectionStore for SqliteStore {
    fn read_session(
        &self,
        session_id: &str,
        scope: TurnAdmissionScope<'_>,
    ) -> Result<Option<ModelRef>, ModelSelectionError> {
        self.read_session_model_selection(session_id, scope)
            .map_err(selection_error)
    }

    fn write_session(
        &self,
        session_id: &str,
        scope: TurnAdmissionScope<'_>,
        model: &ModelRef,
    ) -> Result<(), ModelSelectionError> {
        self.write_session_model_selection(session_id, scope, model)
            .map_err(selection_error)
    }

    fn read_default(
        &self,
        scope: TurnAdmissionScope<'_>,
    ) -> Result<Option<ModelRef>, ModelSelectionError> {
        self.with_read_connection(|db| {
            Ok(db
                .query_row(
                    "SELECT provider_id, model_id FROM personal_default_models WHERE owner_id = ?1",
                    [owner(scope).unwrap_or(LOCAL_OWNER)],
                    decode_model_ref,
                )
                .optional()?)
        })
        .map_err(selection_error)
    }

    fn write_default(
        &self,
        scope: TurnAdmissionScope<'_>,
        model: Option<&ModelRef>,
    ) -> Result<(), ModelSelectionError> {
        let owner = owner(scope).unwrap_or(LOCAL_OWNER);
        self.with_immediate_write_transaction(|db| {
            self.check_turn_schema(db)?;
            if let Some(model) = model {
                db.execute(
                    "INSERT INTO personal_default_models(owner_id, provider_id, model_id)
                     VALUES (?1, ?2, ?3) ON CONFLICT(owner_id) DO UPDATE
                     SET provider_id = excluded.provider_id, model_id = excluded.model_id",
                    params![owner, model.provider_id, model.model_id],
                )?;
            } else {
                db.execute(
                    "DELETE FROM personal_default_models WHERE owner_id = ?1",
                    [owner],
                )?;
            }
            Ok(())
        })
        .map_err(selection_error)
    }
}

fn selection_error(error: StorageError) -> ModelSelectionError {
    match error {
        StorageError::NotFound(_) => ModelSelectionError::SessionNotFound,
        StorageError::TurnConflict => ModelSelectionError::Conflict,
        StorageError::SessionRecoveryRequired => ModelSelectionError::RecoveryRequired,
        _ => ModelSelectionError::Unavailable,
    }
}

fn owner(scope: TurnAdmissionScope<'_>) -> Option<&str> {
    match scope {
        TurnAdmissionScope::Owner(owner) => Some(owner),
        TurnAdmissionScope::Launcher => None,
    }
}

pub(super) fn require_visible_session(
    db: &Connection,
    session_id: &str,
    scope: TurnAdmissionScope<'_>,
) -> StorageResult<()> {
    let visible: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sessions s JOIN workspaces w USING(workspace_id)
         WHERE s.session_id = ?1 AND (?2 IS NULL OR w.owner_id = ?2))",
        params![session_id, owner(scope)],
        |row| row.get(0),
    )?;
    if visible {
        Ok(())
    } else {
        Err(StorageError::NotFound("session".into()))
    }
}

pub(super) fn read_selection(db: &Connection, session_id: &str) -> StorageResult<Option<ModelRef>> {
    Ok(db
        .query_row(
            "SELECT provider_id, model_id FROM session_model_selections WHERE session_id = ?1",
            [session_id],
            decode_model_ref,
        )
        .optional()?)
}

pub(super) fn save_selection(
    db: &Connection,
    session_id: &str,
    model: &ModelRef,
) -> StorageResult<()> {
    db.execute(
        "INSERT INTO session_model_selections(session_id, provider_id, model_id)
         VALUES (?1, ?2, ?3) ON CONFLICT(session_id) DO UPDATE
         SET provider_id = excluded.provider_id, model_id = excluded.model_id",
        params![session_id, model.provider_id, model.model_id],
    )?;
    Ok(())
}

fn decode_model_ref(row: &rusqlite::Row<'_>) -> rusqlite::Result<ModelRef> {
    Ok(ModelRef {
        provider_id: row.get(0)?,
        model_id: row.get(1)?,
    })
}
