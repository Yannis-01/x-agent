//! Model-domain SQLite operations shared with session and Turn transactions.

use agent_runtime_contracts::TurnAdmissionScope;
use core_contracts::{ModelRef, ModelRouteScope};
use model_access_contracts::{SessionSelectionSource, StoredModelSelection};
use rusqlite::{Connection, OptionalExtension, params};
use sha2::{Digest, Sha256};

/// Returns the model scope and root path of a visible SQLite session.
pub fn model_session_scope(
    db: &Connection,
    session_id: &str,
    scope: TurnAdmissionScope<'_>,
) -> rusqlite::Result<Option<(ModelRouteScope, String)>> {
    db.query_row(
        "SELECT w.owner_id, w.workspace_id, w.root_path
         FROM sessions s JOIN workspaces w USING(workspace_id)
         WHERE s.session_id = ?1 AND (?2 IS NULL OR w.owner_id = ?2)",
        params![session_id, owner(scope)],
        decode_model_scope,
    )
    .optional()
}

/// Result of resolving a workspace visible to the caller.
pub enum ModelWorkspaceMatch {
    /// No visible workspace matches the selector.
    Missing,
    /// A single workspace matched, with its model scope and registered root path.
    Unique(ModelRouteScope, String),
    /// Multiple visible workspaces matched at the highest priority.
    Ambiguous,
}

/// Resolves the exact directory first, then its canonical path if needed.
/// Multiple matches at the selected priority are ambiguous.
pub fn model_workspace_scope(
    db: &Connection,
    scope: TurnAdmissionScope<'_>,
    workspace_id: Option<&str>,
    directory: Option<&str>,
    canonical_directory: Option<&str>,
) -> rusqlite::Result<ModelWorkspaceMatch> {
    if workspace_id.is_none() && directory.is_none() {
        return Ok(ModelWorkspaceMatch::Missing);
    }
    let mut statement = db.prepare(
        "SELECT owner_id, workspace_id, root_path FROM workspaces
         WHERE (?1 IS NULL OR owner_id = ?1)
           AND (?2 IS NULL OR workspace_id = ?2)
           AND (?3 IS NULL OR root_path = ?3 OR root_path = ?4)
         ORDER BY (root_path = ?3) DESC
         LIMIT 2",
    )?;
    let mut matches = statement.query_map(
        params![owner(scope), workspace_id, directory, canonical_directory],
        decode_model_scope,
    )?;
    let Some((scope, root)) = matches.next().transpose()? else {
        return Ok(ModelWorkspaceMatch::Missing);
    };
    let ambiguous = matches
        .next()
        .transpose()?
        .is_some_and(|(_, other_root)| directory.is_none() || root == other_root);
    Ok(if ambiguous {
        ModelWorkspaceMatch::Ambiguous
    } else {
        ModelWorkspaceMatch::Unique(scope, root)
    })
}

/// Checks whether the filters match a visible workspace. An unscoped request is visible.
pub fn model_workspace_visible(
    db: &Connection,
    scope: TurnAdmissionScope<'_>,
    workspace_id: Option<&str>,
    directory: Option<&str>,
) -> rusqlite::Result<bool> {
    if workspace_id.is_none() && directory.is_none() {
        return Ok(true);
    }
    db.query_row(
        "SELECT EXISTS(SELECT 1 FROM workspaces
         WHERE (?1 IS NULL OR owner_id = ?1)
           AND (?2 IS NULL OR workspace_id = ?2)
           AND (?3 IS NULL OR root_path = ?3))",
        params![owner(scope), workspace_id, directory],
        |row| row.get(0),
    )
}

/// Loads the saved model and revision for a session already checked by the caller.
pub fn read_selection(
    db: &Connection,
    session_id: &str,
) -> rusqlite::Result<Option<StoredModelSelection>> {
    db.query_row(
        "SELECT provider_id, model_id, revision FROM session_model_selections WHERE session_id = ?1",
        [session_id],
        |row| Ok(StoredModelSelection { model: decode_model_ref(row)?, revision: row.get(2)? }),
    )
    .optional()
}

/// Stores the session model and increments the revision on an update.
pub fn save_selection(db: &Connection, session_id: &str, model: &ModelRef) -> rusqlite::Result<()> {
    db.execute(
        "INSERT INTO session_model_selections(session_id, provider_id, model_id)
         VALUES (?1, ?2, ?3) ON CONFLICT(session_id) DO UPDATE
         SET provider_id = excluded.provider_id, model_id = excluded.model_id,
             revision = session_model_selections.revision + 1",
        params![session_id, model.provider_id, model.model_id],
    )?;
    Ok(())
}

/// A failure to write a revised session model selection.
pub enum SelectionWriteError {
    /// The SQLite operation failed.
    Sqlite(rusqlite::Error),
    /// The personal default changed after it was read by the caller.
    DefaultChanged,
    /// The session selection revision cannot be incremented.
    RevisionExhausted,
}

impl From<rusqlite::Error> for SelectionWriteError {
    fn from(error: rusqlite::Error) -> Self {
        Self::Sqlite(error)
    }
}

/// Event data for a model switch, prepared in the caller's write transaction.
pub struct ModelSwitch {
    /// Stable event ID derived from the session ID and selection revision.
    pub event_id: String,
    /// Serialized model switch event payload.
    pub payload: String,
    /// SHA-256 digest of the serialized payload.
    pub payload_digest: String,
    /// UTC timestamp recorded by SQLite for this change.
    pub recorded_at: String,
    previous: Option<ModelRef>,
    manual: bool,
}

impl ModelSwitch {
    /// 使用调用方同时提交事件的事务记录手动切换。
    pub fn record_history(
        &self,
        db: &Connection,
        selected: &ModelRef,
        model_name: &dyn Fn(&ModelRef) -> Option<String>,
    ) -> rusqlite::Result<()> {
        if self.manual {
            db.execute(
                "INSERT INTO session_model_switch_history(
                     event_id, from_provider_id, from_model_id, from_model_name, to_model_name
                 ) VALUES (?1, ?2, ?3, ?4, ?5)",
                params![
                    self.event_id,
                    self.previous
                        .as_ref()
                        .and_then(|model| model.provider_id.as_ref()),
                    self.previous.as_ref().map(|model| &model.model_id),
                    self.previous.as_ref().and_then(model_name),
                    model_name(selected),
                ],
            )?;
        }
        Ok(())
    }
}

/// 调用方在同一事务中核验会话状态并追加返回的切换事件。
pub fn change_selection(
    db: &Connection,
    session_id: &str,
    default_owner: &str,
    model: &ModelRef,
    previous_default: Option<&ModelRef>,
    source: SessionSelectionSource<'_>,
) -> Result<Option<ModelSwitch>, SelectionWriteError> {
    if let SessionSelectionSource::RestoreDefault { expected_personal } = source
        && read_default(db, default_owner)?.as_ref() != expected_personal
    {
        return Err(SelectionWriteError::DefaultChanged);
    }
    let stored = read_selection(db, session_id)?;
    if stored.as_ref().is_some_and(|stored| &stored.model == model) {
        return Ok(None);
    }
    let revision = stored
        .as_ref()
        .map_or(Some(1), |stored| stored.revision.checked_add(1))
        .ok_or(SelectionWriteError::RevisionExhausted)?;
    save_selection(db, session_id, model)?;
    let previous = stored
        .map(|stored| stored.model)
        .or_else(|| previous_default.cloned());
    if previous.as_ref() == Some(model) {
        return Ok(None);
    }
    let recorded_at = db.query_row("SELECT strftime('%Y-%m-%dT%H:%M:%fZ', 'now')", [], |row| {
        row.get(0)
    })?;
    let payload = serde_json::json!({
        "sessionID": session_id, "model": model.model_id, "provider": model.provider_id,
    })
    .to_string();
    Ok(Some(ModelSwitch {
        event_id: format!("{session_id}:model:{revision}"),
        payload_digest: format!("{:x}", Sha256::digest(payload.as_bytes())),
        payload,
        recorded_at,
        previous,
        manual: matches!(source, SessionSelectionSource::Manual),
    }))
}

/// Loads the personal default for an owner when one has been saved.
pub fn read_default(db: &Connection, owner: &str) -> rusqlite::Result<Option<ModelRef>> {
    db.query_row(
        "SELECT provider_id, model_id FROM personal_default_models WHERE owner_id = ?1",
        [owner],
        decode_model_ref,
    )
    .optional()
}

/// Fills a Turn's vacant model binding and returns whether a row was updated.
pub fn write_turn_model_binding(
    db: &Connection,
    turn_id: &str,
    model: &ModelRef,
    revision: Option<i64>,
    source: &str,
    model_name: Option<&str>,
) -> rusqlite::Result<bool> {
    let written = db.execute(
        "UPDATE turn_text_provider_bindings
         SET provider_id = ?2, model_id = ?3, selection_revision = ?4,
             selection_source = ?5, model_name = ?6
         WHERE turn_id = ?1 AND provider_id IS NULL AND model_id IS NULL",
        params![
            turn_id,
            model.provider_id,
            model.model_id,
            revision,
            source,
            model_name
        ],
    )?;
    Ok(written == 1)
}

/// Sets the owner's personal default and display name, or clears the preference.
pub fn write_default(
    db: &Connection,
    owner: &str,
    model: Option<&ModelRef>,
    model_name: Option<&str>,
) -> rusqlite::Result<()> {
    if let Some(model) = model {
        db.execute(
            "INSERT INTO personal_default_models(owner_id, provider_id, model_id, model_name)
             VALUES (?1, ?2, ?3, ?4) ON CONFLICT(owner_id) DO UPDATE
             SET provider_id = excluded.provider_id, model_id = excluded.model_id,
                 model_name = excluded.model_name",
            params![owner, model.provider_id, model.model_id, model_name],
        )?;
    } else {
        db.execute(
            "DELETE FROM personal_default_models WHERE owner_id = ?1",
            [owner],
        )?;
    }
    Ok(())
}

fn owner(scope: TurnAdmissionScope<'_>) -> Option<&str> {
    match scope {
        TurnAdmissionScope::Owner(owner) => Some(owner),
        TurnAdmissionScope::Launcher => None,
    }
}

fn decode_model_scope(row: &rusqlite::Row<'_>) -> rusqlite::Result<(ModelRouteScope, String)> {
    Ok((
        ModelRouteScope::new(row.get::<_, String>(0)?, Some(row.get(1)?)),
        row.get(2)?,
    ))
}

fn decode_model_ref(row: &rusqlite::Row<'_>) -> rusqlite::Result<ModelRef> {
    Ok(ModelRef {
        provider_id: row.get(0)?,
        model_id: row.get(1)?,
    })
}
