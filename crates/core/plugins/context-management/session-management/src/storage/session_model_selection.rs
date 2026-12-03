//! 会话模型选择与工作区目录查询的持久授权边界。

use crate::storage::{
    SqliteStore, StorageError, StorageResult, events::append_event_to, session_create::LOCAL_OWNER,
    session_lifecycle::require_open_session, session_recovery::read_session_recovery,
};
use agent_runtime_contracts::TurnAdmissionScope;
use core_contracts::{ModelRef, ModelRouteScope};
use model_access_contracts::{
    ModelSelectionError, ModelSelectionStore, SessionSelectionSource, StoredModelSelection,
};
use rusqlite::{Connection, OptionalExtension, params};
use sha2::{Digest, Sha256};

impl SqliteStore {
    pub fn model_session_scope(
        &self,
        session_id: &str,
        scope: TurnAdmissionScope<'_>,
    ) -> StorageResult<Option<(ModelRouteScope, String)>> {
        self.with_read_connection(|db| {
            Ok(db
                .query_row(
                    "SELECT w.owner_id, w.workspace_id, w.root_path
                 FROM sessions s JOIN workspaces w USING(workspace_id)
                 WHERE s.session_id = ?1 AND (?2 IS NULL OR w.owner_id = ?2)",
                    params![session_id, owner(scope)],
                    decode_model_scope,
                )
                .optional()?)
        })
    }

    pub fn model_workspace_scope(
        &self,
        scope: TurnAdmissionScope<'_>,
        workspace_id: Option<&str>,
        directory: Option<&str>,
    ) -> StorageResult<Option<(ModelRouteScope, String)>> {
        if workspace_id.is_none() && directory.is_none() {
            return Ok(None);
        }
        self.with_read_connection(|db| {
            let mut statement = db.prepare(
                "SELECT owner_id, workspace_id, root_path FROM workspaces
                 WHERE (?1 IS NULL OR owner_id = ?1)
                   AND (?2 IS NULL OR workspace_id = ?2)
                   AND (?3 IS NULL OR root_path = ?3)
                 LIMIT 2",
            )?;
            let matches = statement
                .query_map(
                    params![owner(scope), workspace_id, directory],
                    decode_model_scope,
                )?
                .collect::<Result<Vec<_>, _>>()?;
            let mut matches = matches.into_iter();
            let first = matches.next();
            Ok(if matches.next().is_none() {
                first
            } else {
                None
            })
        })
    }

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
        self.read_session_model_selection_versioned(session_id, scope)
            .map(|stored| stored.map(|stored| stored.model))
    }

    fn read_session_model_selection_versioned(
        &self,
        session_id: &str,
        scope: TurnAdmissionScope<'_>,
    ) -> StorageResult<Option<StoredModelSelection>> {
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
        self.write_selection_change(
            session_id,
            scope,
            model,
            None,
            SessionSelectionSource::Manual,
        )
    }

    fn write_selection_change(
        &self,
        session_id: &str,
        scope: TurnAdmissionScope<'_>,
        model: &ModelRef,
        previous_default: Option<&ModelRef>,
        source: SessionSelectionSource<'_>,
    ) -> StorageResult<()> {
        self.with_immediate_write_transaction(|db| {
            self.check_turn_schema(db)?;
            require_visible_session(db, session_id, scope)?;
            require_open_session(db, session_id)?;
            if read_session_recovery(db, session_id)?.is_some_and(|recovery| recovery.is_isolated())
            {
                return Err(StorageError::SessionRecoveryRequired);
            }
            if let SessionSelectionSource::RestoreDefault { expected_personal } = source
                && read_default(db, scope)?.as_ref() != expected_personal
            {
                return Err(StorageError::TurnConflict);
            }
            let stored = read_selection(db, session_id)?;
            if stored.as_ref().is_some_and(|stored| &stored.model == model) {
                return Ok(());
            }
            let revision = stored.as_ref().map_or(Some(1), |stored| stored.revision.checked_add(1))
                .ok_or_else(|| StorageError::Conflict("model selection revision exhausted".into()))?;
            save_selection(db, session_id, model)?;
            let previous = stored.as_ref().map(|stored| &stored.model).or(previous_default);
            if previous == Some(model) {
                return Ok(());
            }
            let event_id = format!("{session_id}:model:{revision}");
            let now: String = db.query_row(
                "SELECT strftime('%Y-%m-%dT%H:%M:%fZ', 'now')", [], |row| row.get(0),
            )?;
            let payload = serde_json::json!({
                "sessionID": session_id, "model": model.model_id, "provider": model.provider_id,
            }).to_string();
            append_event_to(
                db, &event_id, session_id, None, "ModelSwitched", 1, Some(&payload),
                &format!("{:x}", Sha256::digest(payload.as_bytes())), None, &now,
            )?;
            if matches!(source, SessionSelectionSource::Manual) {
                db.execute(
                    "INSERT INTO session_model_switch_history(event_id, from_provider_id, from_model_id)
                     VALUES (?1, ?2, ?3)",
                    params![
                        event_id,
                        previous.map(|previous| &previous.provider_id),
                        previous.map(|previous| &previous.model_id),
                    ],
                )?;
            }
            Ok(())
        })
    }
}

impl ModelSelectionStore for SqliteStore {
    fn read_session(
        &self,
        session_id: &str,
        scope: TurnAdmissionScope<'_>,
    ) -> Result<Option<StoredModelSelection>, ModelSelectionError> {
        self.read_session_model_selection_versioned(session_id, scope)
            .map_err(selection_error)
    }

    fn session_scope(
        &self,
        session_id: &str,
        scope: TurnAdmissionScope<'_>,
    ) -> Result<ModelRouteScope, ModelSelectionError> {
        self.model_session_scope(session_id, scope)
            .map_err(selection_error)?
            .map(|(scope, _)| scope)
            .ok_or(ModelSelectionError::SessionNotFound)
    }

    fn write_session(
        &self,
        session_id: &str,
        scope: TurnAdmissionScope<'_>,
        model: &ModelRef,
        previous_default: Option<&ModelRef>,
        source: SessionSelectionSource<'_>,
    ) -> Result<(), ModelSelectionError> {
        self.write_selection_change(session_id, scope, model, previous_default, source)
            .map_err(selection_error)
    }

    fn read_default(
        &self,
        scope: TurnAdmissionScope<'_>,
    ) -> Result<Option<ModelRef>, ModelSelectionError> {
        self.with_read_connection(|db| read_default(db, scope))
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

fn read_default(db: &Connection, scope: TurnAdmissionScope<'_>) -> StorageResult<Option<ModelRef>> {
    Ok(db
        .query_row(
            "SELECT provider_id, model_id FROM personal_default_models WHERE owner_id = ?1",
            [owner(scope).unwrap_or(LOCAL_OWNER)],
            decode_model_ref,
        )
        .optional()?)
}

fn decode_model_scope(row: &rusqlite::Row<'_>) -> rusqlite::Result<(ModelRouteScope, String)> {
    Ok((
        ModelRouteScope::new(row.get::<_, String>(0)?, Some(row.get(1)?)),
        row.get(2)?,
    ))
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

pub(super) fn read_selection(
    db: &Connection,
    session_id: &str,
) -> StorageResult<Option<StoredModelSelection>> {
    Ok(db
        .query_row(
            "SELECT provider_id, model_id, revision FROM session_model_selections WHERE session_id = ?1",
            [session_id],
            |row| Ok(StoredModelSelection { model: decode_model_ref(row)?, revision: row.get(2)? }),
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
         SET provider_id = excluded.provider_id, model_id = excluded.model_id,
             revision = session_model_selections.revision + 1",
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
