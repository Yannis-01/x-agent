//! 本机会话在主存储里的登记：写入会话记录、首个分支和 `SessionCreated` 事实。
//!
//! 会话的建立由会话插件完成，不经过这里；这个登记只供仍在主存储上工作的功能及其测试使用。

use crate::storage::{SqliteStore, StorageError, StorageResult};
use core_contracts::ModelRef;
use model_selection_storage::sqlite::save_selection;
use rusqlite::{Transaction, params};

pub(super) const LOCAL_OWNER: &str = "local-user";
const LOCAL_WORKSPACE: &str = "workspace-local";

impl SqliteStore {
    /// 在默认工作区下登记一个本机会话。
    pub fn create_legacy_local_session(&self, session_id: &str) -> StorageResult<()> {
        self.create_local_session_with_model(session_id, None)
    }

    /// 在默认工作区下登记一个本机会话，并记下它选定的模型。
    pub fn create_local_session_with_model(
        &self,
        session_id: &str,
        initial_model: Option<&ModelRef>,
    ) -> StorageResult<()> {
        self.with_immediate_write_transaction(|transaction| {
            insert_local_session(transaction, LOCAL_WORKSPACE, session_id, initial_model)
        })
    }
}

fn insert_local_session(
    transaction: &Transaction<'_>,
    workspace_id: &str,
    session_id: &str,
    initial_model: Option<&ModelRef>,
) -> StorageResult<()> {
    // 只补齐首版预设工作区，其余 ID 必须已经属于本机主体。
    if workspace_id == LOCAL_WORKSPACE {
        transaction.execute(
            "INSERT INTO workspaces(workspace_id, owner_id, root_path, policy_snapshot_id,
                created_at, updated_at)
             VALUES (?1, ?2, '.', 'policy-default', CURRENT_TIMESTAMP, CURRENT_TIMESTAMP)
             ON CONFLICT(workspace_id) DO NOTHING",
            params![LOCAL_WORKSPACE, LOCAL_OWNER],
        )?;
    }
    let authorized: bool = transaction.query_row(
        "SELECT EXISTS(SELECT 1 FROM workspaces WHERE workspace_id = ?1 AND owner_id = ?2)",
        params![workspace_id, LOCAL_OWNER],
        |row| row.get(0),
    )?;
    if !authorized {
        return Err(StorageError::NotFound("workspace".into()));
    }
    let profile = crate::storage::profile_snapshots::active_profile_id(transaction)?;
    // 创建时固定有效 Profile 和保留截止时间，配置变更与请求重试均不改写既有会话。
    let (created_at, retention_until) = session_retention(transaction, profile.as_deref())?;
    let profile = profile.as_deref().unwrap_or("config-default");
    transaction.execute(
        "INSERT INTO sessions(session_id, workspace_id, state, state_version, config_snapshot_id,
            retention_until, created_at, updated_at)
         VALUES (?1, ?2, 'Active', 0, ?3, ?4, ?5, ?5)",
        params![
            session_id,
            workspace_id,
            profile,
            retention_until,
            created_at
        ],
    )?;
    transaction.execute(
        "INSERT INTO session_branches(branch_id, session_id, parent_branch_id, fork_event_id,
            config_snapshot_id, plugin_versions_json, created_at)
         VALUES ('branch-' || ?1, ?1, NULL, 'genesis', ?2, '{}', ?3)",
        params![session_id, profile, created_at],
    )?;
    if let Some(model) = initial_model {
        save_selection(transaction, session_id, model)?;
    }
    crate::storage::event_delivery::stage_fact(
        transaction,
        session_id,
        "SessionCreated",
        serde_json::json!({"sessionID":session_id}),
    )?;
    Ok(())
}

fn session_retention(
    transaction: &Transaction<'_>,
    profile_id: Option<&str>,
) -> StorageResult<(String, String)> {
    let days = match profile_id {
        Some(id) => transaction
            .query_row(
                "SELECT CASE WHEN json_valid(effective_config_json) THEN
                    CASE WHEN json_type(effective_config_json, '$.session.retention_days') = 'integer'
                    THEN json_extract(effective_config_json, '$.session.retention_days') END
                 END FROM config_snapshots WHERE snapshot_id = ?1",
                [id],
                |row| row.get::<_, Option<i64>>(0),
            )?
            .and_then(|days| u32::try_from(days).ok()),
        None => Some(configuration_and_feature_flags_contracts::config::Profile::default().session.retention_days),
    }
    .filter(|days| *days > 0)
    .ok_or_else(|| {
        StorageError::Conflict("invalid session.retention_days in active Profile".into())
    })?;
    // 旧快照可能未经过当前日期范围校验。由 SQLite 同时确定创建时间和截止时间。
    let (created_at, cutoff): (String, Option<String>) = transaction.query_row(
        "SELECT CURRENT_TIMESTAMP, strftime('%Y-%m-%dT%H:%M:%fZ', CURRENT_TIMESTAMP, ?1)",
        [format!("+{days} days")],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    let cutoff = cutoff.ok_or_else(|| {
        StorageError::Conflict("session retention_until exceeds the SQLite date range".into())
    })?;
    Ok((created_at, cutoff))
}
