//! 按签名包存储不可变基准和可提交的业务状态，由应用层协调迁移与发布。

use crate::storage::{SqliteStore, StorageError, StorageResult, attachment_gc::is_file_digest};
use rusqlite::{Connection, OptionalExtension, params};
use sha2::{Digest, Sha256};
use std::fmt;

mod business;
mod migration;
mod selections;
pub use business::{PluginBusinessState, PluginStateCall, PluginStateCallPlan};
pub use migration::PluginStateMigration;
pub(crate) use migration::{complete_admin_migration, reject_admin_migration};

pub const MAX_PLUGIN_STATE_BYTES: usize = 64 * 1024;

/// 为给定源 Schema 摘要与字节、目标 Schema 摘要与字节执行纯校验。
pub type PluginStateMigrationVerifier<'a> = &'a dyn Fn(&str, &[u8], &str, &[u8]) -> bool;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PluginStatePin<'a> {
    pub plugin_id: &'a str,
    pub plugin_version: &'a str,
    pub package_sha256: &'a str,
    pub schema_sha256: &'a str,
}

#[derive(Clone, Eq, PartialEq)]
pub struct PluginPrivateState {
    pub state_sha256: String,
    pub json: Vec<u8>,
}

impl fmt::Debug for PluginPrivateState {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("PluginPrivateState")
            .field("state_sha256", &self.state_sha256)
            .field("byte_count", &self.json.len())
            .finish()
    }
}

impl SqliteStore {
    /// 应用须先用签名包指定的 Schema 验证初始状态。已经持久固定的字节不可覆盖。
    pub fn initialize_plugin_state(
        &self,
        pin: PluginStatePin<'_>,
        json: &[u8],
    ) -> StorageResult<PluginPrivateState> {
        self.initialize_private_state(pin, json, false)
    }

    /// 离线初始导入只允许本插件的第一个固定版本。同一输入可重试。
    pub fn import_initial_plugin_state(
        &self,
        pin: PluginStatePin<'_>,
        json: &[u8],
    ) -> StorageResult<PluginPrivateState> {
        self.initialize_private_state(pin, json, true)
    }

    fn initialize_private_state(
        &self,
        pin: PluginStatePin<'_>,
        json: &[u8],
        require_first_version: bool,
    ) -> StorageResult<PluginPrivateState> {
        pin.validate()?;
        let state = PluginPrivateState::new(json)?;
        self.with_durable_transaction(|tx| {
            if require_first_version
                && tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM plugin_private_states
                   WHERE plugin_id=?1 AND (plugin_version!=?2 OR package_sha256!=?3))",
                    params![pin.plugin_id, pin.plugin_version, pin.package_sha256],
                    |row| row.get::<_, bool>(0),
                )?
            {
                return Err(conflict());
            }
            if let Some(existing) = load(tx, pin)? {
                return if existing == state {
                    Ok(existing)
                } else {
                    Err(conflict())
                };
            }
            // 不允许普通初始化抢占一个已由治理命令固定的目标版本。
            let reserved: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM plugin_state_migrations
                   WHERE plugin_id=?1 AND target_version=?2 AND target_package_sha256=?3
                     AND phase IN ('Started','Verified'))",
                params![pin.plugin_id, pin.plugin_version, pin.package_sha256],
                |row| row.get(0),
            )?;
            if reserved {
                return Err(conflict());
            }
            insert(tx, pin, &state)?;
            Ok(state)
        })
    }

    /// 已验证但尚未随切流回执提交的暂存内容不参加普通读取。
    pub fn load_plugin_state(
        &self,
        pin: PluginStatePin<'_>,
    ) -> StorageResult<Option<PluginPrivateState>> {
        pin.validate()?;
        self.with_read_connection(|db| load(db, pin))
    }
}

impl PluginStatePin<'_> {
    fn validate(self) -> StorageResult<()> {
        if [self.plugin_id, self.plugin_version]
            .into_iter()
            .any(|value| {
                value.len() > 128 || value.trim().is_empty() || value.chars().any(char::is_control)
            })
            || !is_file_digest(self.package_sha256)
            || !is_file_digest(self.schema_sha256)
        {
            return Err(conflict());
        }
        Ok(())
    }
}

impl PluginPrivateState {
    fn new(json: &[u8]) -> StorageResult<Self> {
        if json.len() > MAX_PLUGIN_STATE_BYTES
            || serde_json::from_slice::<serde_json::Value>(json).is_err()
        {
            return Err(conflict());
        }
        Ok(Self {
            state_sha256: format!("{:x}", Sha256::digest(json)),
            json: json.into(),
        })
    }

    fn checked(json: &[u8], expected_sha256: &str) -> StorageResult<Self> {
        let saved = Self::new(json)?;
        if saved.state_sha256 != expected_sha256 {
            return Err(conflict());
        }
        Ok(saved)
    }
}

fn load(db: &Connection, pin: PluginStatePin<'_>) -> StorageResult<Option<PluginPrivateState>> {
    let stored: Option<(String, String, Vec<u8>)> = db
        .query_row(
            "SELECT schema_sha256, state_sha256, state_json FROM plugin_private_states
         WHERE plugin_id=?1 AND plugin_version=?2 AND package_sha256=?3",
            params![pin.plugin_id, pin.plugin_version, pin.package_sha256],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()?;
    stored
        .map(|(schema, digest, bytes)| {
            if schema != pin.schema_sha256 {
                return Err(conflict());
            }
            PluginPrivateState::checked(&bytes, &digest)
        })
        .transpose()
}

fn insert(
    db: &Connection,
    pin: PluginStatePin<'_>,
    state: &PluginPrivateState,
) -> StorageResult<()> {
    db.execute(
        "INSERT INTO plugin_private_states
             (plugin_id,plugin_version,package_sha256,schema_sha256,state_sha256,state_json)
         VALUES (?1,?2,?3,?4,?5,?6)",
        params![
            pin.plugin_id,
            pin.plugin_version,
            pin.package_sha256,
            pin.schema_sha256,
            state.state_sha256,
            state.json
        ],
    )?;
    Ok(())
}

fn conflict() -> StorageError {
    StorageError::Conflict("plugin private state or migration evidence conflicts".into())
}
