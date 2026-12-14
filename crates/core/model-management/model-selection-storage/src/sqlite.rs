//! Model-domain SQLite operations shared with session and Turn transactions.

use agent_runtime_contracts::{AdmissionModel, TurnAdmissionScope};
use core_contracts::{ModelRef, ModelRouteScope};
use model_access_contracts::{SessionSelectionSource, StoredModelSelection};
use rusqlite::{Connection, OptionalExtension, Transaction, params};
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
        "SELECT json_extract(metadata_json, '$.model_selection.current_model.provider_id'),
                json_extract(metadata_json, '$.model_selection.current_model.model_id'),
                json_extract(metadata_json, '$.model_selection.revision')
         FROM sessions WHERE session_id = ?1
           AND json_type(metadata_json, '$.model_selection.current_model') IS NOT NULL",
        [session_id],
        |row| {
            Ok(StoredModelSelection {
                model: decode_model_ref(row)?,
                revision: row.get(2)?,
            })
        },
    )
    .optional()
}

/// Stores the session model and increments the revision on an update.
/// Session creation hook. Run it in the transaction that inserts the session.
pub fn initialize_session_selection(
    transaction: &Transaction<'_>,
    session_id: &str,
    model: Option<&ModelRef>,
) -> rusqlite::Result<()> {
    if let Some(model) = model {
        save_selection(transaction, session_id, model)?;
    }
    Ok(())
}

fn save_selection(db: &Connection, session_id: &str, model: &ModelRef) -> rusqlite::Result<()> {
    let changed = db.execute(
        "UPDATE sessions SET metadata_json = json_set(metadata_json,
             '$.model_selection.current_model', json_object('version', 2, 'provider_id', ?2, 'model_id', ?3),
             '$.model_selection.revision', coalesce(json_extract(metadata_json, '$.model_selection.revision'), 0) + 1)
         WHERE session_id = ?1 AND length(?2) > 0 AND length(?3) > 0",
        params![session_id, model.provider_id, model.model_id],
    )?;
    if changed != 1 {
        return Err(rusqlite::Error::QueryReturnedNoRows);
    }
    Ok(())
}

/// A failure to write a revised session model selection.
pub enum SelectionWriteError {
    /// The SQLite operation failed.
    Sqlite(rusqlite::Error),
    /// The personal default changed after it was read by the caller.
    DefaultChanged,
    /// The admitted model no longer matches the request or saved selection.
    AdmissionConflict,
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
    /// The event type and schema version used by the session journal.
    pub fn kind(&self) -> (&'static str, i64) {
        ("ModelSwitched", 1)
    }

    /// 使用调用方同时提交事件的事务记录手动切换。
    fn record_history(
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

pub struct SessionSelectionChange<'a> {
    pub session_id: &'a str,
    pub default_owner: &'a str,
    pub model: &'a ModelRef,
    pub previous_default: Option<&'a ModelRef>,
    pub source: SessionSelectionSource<'a>,
    pub model_name: &'a dyn Fn(&ModelRef) -> Option<String>,
}

/// Run the selection change and journal callback using the caller's existing write transaction.
pub fn apply_session_selection<E: From<SelectionWriteError>>(
    transaction: &Transaction<'_>,
    change: SessionSelectionChange<'_>,
    append_event: impl FnOnce(&Transaction<'_>, &ModelSwitch) -> Result<(), E>,
) -> Result<(), E> {
    if let Some(event) = change_selection(transaction, &change)? {
        append_event(transaction, &event)?;
        event
            .record_history(transaction, change.model, change.model_name)
            .map_err(SelectionWriteError::from)?;
    }
    Ok(())
}

fn change_selection(
    db: &Connection,
    change: &SessionSelectionChange<'_>,
) -> Result<Option<ModelSwitch>, SelectionWriteError> {
    let SessionSelectionChange {
        session_id,
        default_owner,
        model,
        previous_default,
        source,
        ..
    } = *change;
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

pub struct TurnModelBinding<'a> {
    model: AdmissionModel<'a>,
    source: &'static str,
}

impl<'a> TurnModelBinding<'a> {
    /// Validate the model against the selection visible in the Turn admission transaction.
    pub fn prepare(
        transaction: &Transaction<'_>,
        session_id: &str,
        explicit: Option<&ModelRef>,
        model: Option<AdmissionModel<'a>>,
        has_provider: bool,
    ) -> Result<Option<Self>, SelectionWriteError> {
        if let Some(explicit) = explicit
            && model
                .as_ref()
                .is_none_or(|model| model.selected != explicit)
        {
            return Err(SelectionWriteError::AdmissionConflict);
        }
        let Some(model) = model else {
            return Ok(None);
        };
        if !has_provider {
            return Err(SelectionWriteError::AdmissionConflict);
        }
        let source = if explicit.is_some() {
            "sdk_override"
        } else {
            let stored = read_selection(transaction, session_id)?;
            if stored.as_ref().map(|stored| &stored.model) != model.expected
                || stored.as_ref().map(|stored| stored.revision) != model.expected_revision
            {
                return Err(SelectionWriteError::AdmissionConflict);
            }
            if model.expected.is_some() {
                "session"
            } else {
                "default"
            }
        };
        Ok(Some(Self { model, source }))
    }

    pub fn event_binding_json(&self) -> String {
        serde_json::json!({
            "selected": self.model.selected,
            "selection_revision": self.model.expected_revision,
            "source": self.source,
        })
        .to_string()
    }

    /// Persist the binding after the session store creates the Turn rows.
    pub fn persist(
        &self,
        transaction: &Transaction<'_>,
        turn_id: &str,
        model_name: Option<&str>,
    ) -> Result<(), SelectionWriteError> {
        if !write_turn_model_binding(
            transaction,
            turn_id,
            self.model.selected,
            self.model.expected_revision,
            self.source,
            model_name,
        )? {
            return Err(SelectionWriteError::AdmissionConflict);
        }
        Ok(())
    }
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
