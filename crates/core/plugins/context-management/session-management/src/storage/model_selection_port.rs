//! 将模型域的 SQL 操作接入主库会话事务与事件日志。

use super::{
    SqliteStore, StorageError, StorageResult, events::append_event_to, session_create::LOCAL_OWNER,
    session_lifecycle::require_open_session, session_recovery::read_session_recovery,
};
use agent_model_selection_storage::sqlite::{
    self as models, ModelWorkspaceMatch, SelectionWriteError, SessionSelectionChange,
};
use agent_runtime_contracts::TurnAdmissionScope;
use core_contracts::{ModelRef, ModelRouteScope};
use model_access_contracts::{
    ModelSelectionError, ModelSelectionStore, SessionSelectionSource, StoredModelSelection,
};
use rusqlite::{Connection, params};

impl SqliteStore {
    /// 仅在升级时交接旧转录会话的选择。主库不再参与转录会话的在线读写。
    pub fn pending_model_imports(&self) -> StorageResult<Vec<(String, i64, String)>> {
        self.with_read_connection(|db| {
            let mut query = db.prepare(
                "SELECT session_id, session_created_at_ms, value FROM pending_session_meta_imports
                 WHERE plugin_name='model_selection' AND name='current_model'",
            )?;
            let rows = query.query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        })
    }

    /// 仅在转录已耐久提交或已存在新版本值时确认导入。
    pub fn finish_model_import(&self, id: &str, created: i64) -> StorageResult<()> {
        self.with_immediate_write_transaction(|tx| {
            tx.execute(
                "DELETE FROM pending_session_meta_imports
                 WHERE session_id=?1 AND session_created_at_ms=?2
                   AND plugin_name='model_selection' AND name='current_model'",
                params![id, created],
            )?;
            Ok(())
        })
    }

    /// 旧主库会话的首次读回填。事务内重读，不能覆盖过程中的手动切换。
    pub fn initialize_missing_selection(
        &self,
        id: &str,
        scope: TurnAdmissionScope<'_>,
        model: &ModelRef,
    ) -> Result<StoredModelSelection, ModelSelectionError> {
        self.with_immediate_write_transaction(|tx| {
            require_visible_session(tx, id, scope)?;
            if let Some(saved) = models::read_selection(tx, id)? {
                return Ok(saved);
            }
            require_open_session(tx, id)?;
            if read_session_recovery(tx, id)?.is_some_and(|recovery| recovery.is_isolated()) {
                return Err(StorageError::SessionRecoveryRequired);
            }
            models::initialize_session_selection(tx, id, Some(model))?;
            Ok(StoredModelSelection {
                model: model.clone(),
                revision: 1,
            })
        })
        .map_err(selection_error)
    }

    /// 读取调用者可见的会话所对应的模型路由作用域。
    pub fn model_session_scope(
        &self,
        session_id: &str,
        scope: TurnAdmissionScope<'_>,
    ) -> StorageResult<Option<(ModelRouteScope, String)>> {
        self.with_read_connection(|db| Ok(models::model_session_scope(db, session_id, scope)?))
    }

    /// 根据工作区 ID 或目录查找调用者可见的模型路由作用域。
    pub fn model_workspace_scope(
        &self,
        scope: TurnAdmissionScope<'_>,
        workspace_id: Option<&str>,
        directory: Option<&str>,
        canonical_directory: Option<&str>,
    ) -> StorageResult<ModelWorkspaceMatch> {
        self.with_read_connection(|db| {
            Ok(models::model_workspace_scope(
                db,
                scope,
                workspace_id,
                directory,
                canonical_directory,
            )?)
        })
    }

    /// 检查指定的工作区或目录是否对调用者可见。
    pub fn model_workspace_visible(
        &self,
        scope: TurnAdmissionScope<'_>,
        workspace_id: Option<&str>,
        directory: Option<&str>,
    ) -> StorageResult<bool> {
        self.with_read_connection(|db| {
            Ok(models::model_workspace_visible(
                db,
                scope,
                workspace_id,
                directory,
            )?)
        })
    }

    /// 读取可见会话在主库里保存的模型选择。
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
            Ok(models::read_selection(db, session_id)?)
        })
    }

    /// 将模型保存为可见会话的手动选择。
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
            &|_| None,
        )
    }

    /// 保存会话模型选择，并在同一事务中记录切换前后的模型显示名。
    pub fn write_session_with_names(
        &self,
        session_id: &str,
        scope: TurnAdmissionScope<'_>,
        model: &ModelRef,
        previous_default: Option<&ModelRef>,
        source: SessionSelectionSource<'_>,
        model_name: &dyn Fn(&ModelRef) -> Option<String>,
    ) -> Result<(), ModelSelectionError> {
        self.write_selection_change(
            session_id,
            scope,
            model,
            previous_default,
            source,
            model_name,
        )
        .map_err(selection_error)
    }

    fn write_selection_change(
        &self,
        session_id: &str,
        scope: TurnAdmissionScope<'_>,
        model: &ModelRef,
        previous_default: Option<&ModelRef>,
        source: SessionSelectionSource<'_>,
        model_name: &dyn Fn(&ModelRef) -> Option<String>,
    ) -> StorageResult<()> {
        self.with_immediate_write_transaction(|db| {
            self.check_turn_schema(db)?;
            require_visible_session(db, session_id, scope)?;
            require_open_session(db, session_id)?;
            if read_session_recovery(db, session_id)?.is_some_and(|recovery| recovery.is_isolated())
            {
                return Err(StorageError::SessionRecoveryRequired);
            }
            models::apply_session_selection(
                db,
                SessionSelectionChange {
                    session_id,
                    default_owner: owner(scope).unwrap_or(LOCAL_OWNER),
                    model,
                    previous_default,
                    source,
                    model_name,
                },
                |transaction, event| {
                    let (event_type, version) = event.kind();
                    append_event_to(
                        transaction,
                        &event.event_id,
                        session_id,
                        None,
                        event_type,
                        version,
                        Some(&event.payload),
                        &event.payload_digest,
                        None,
                        &event.recorded_at,
                    )?;
                    Ok(())
                },
            )
        })
    }
}

impl From<SelectionWriteError> for StorageError {
    fn from(error: SelectionWriteError) -> Self {
        match error {
            SelectionWriteError::Sqlite(error) => error.into(),
            SelectionWriteError::DefaultChanged | SelectionWriteError::AdmissionConflict => {
                Self::TurnConflict
            }
            SelectionWriteError::RevisionExhausted => {
                Self::Conflict("model selection revision exhausted".into())
            }
        }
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
        self.write_session_with_names(session_id, scope, model, previous_default, source, &|_| {
            None
        })
    }

    fn read_default(
        &self,
        scope: TurnAdmissionScope<'_>,
    ) -> Result<Option<ModelRef>, ModelSelectionError> {
        self.with_read_connection(|db| {
            Ok(models::read_default(
                db,
                owner(scope).unwrap_or(LOCAL_OWNER),
            )?)
        })
        .map_err(selection_error)
    }

    fn write_default(
        &self,
        scope: TurnAdmissionScope<'_>,
        model: Option<&ModelRef>,
    ) -> Result<(), ModelSelectionError> {
        self.write_default_with_name(scope, model, None)
    }
}

impl SqliteStore {
    /// 保存个人默认模型及其可选显示名，省略模型时清除个人默认值。
    pub fn write_default_with_name(
        &self,
        scope: TurnAdmissionScope<'_>,
        model: Option<&ModelRef>,
        model_name: Option<&str>,
    ) -> Result<(), ModelSelectionError> {
        self.with_immediate_write_transaction(|db| {
            self.check_turn_schema(db)?;
            Ok(models::write_default(
                db,
                owner(scope).unwrap_or(LOCAL_OWNER),
                model,
                model_name,
            )?)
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
