//! `usage` 表的 SQLite 存储：独立 `usage.db`，连接与锁的组织方式与 `SqliteMetaStore` 相同。
//!
//! 表只保存模型请求成功结束时的逐请求用量，不提供读取接口；写入方只有 `context` 插件。

use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard};

use rusqlite::{Connection, params};

/// `usage` 表的建表语句。列顺序与任务约定一致，`session_id` 和 `agent_id` 可空。
pub(crate) const USAGE_SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS usage (
    session_id    TEXT,
    agent_id      TEXT,
    provider      TEXT NOT NULL,
    model         TEXT NOT NULL,
    input_token   INTEGER NOT NULL,
    output_token  INTEGER NOT NULL,
    cache_read    INTEGER NOT NULL,
    cache_create  INTEGER NOT NULL,
    request_id    TEXT NOT NULL
);
";

/// 一行模型请求用量。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct UsageRow {
    pub(crate) session_id: Option<String>,
    pub(crate) agent_id: Option<String>,
    pub(crate) provider: String,
    pub(crate) model: String,
    pub(crate) input_token: u64,
    pub(crate) output_token: u64,
    pub(crate) cache_read: u64,
    pub(crate) cache_create: u64,
    pub(crate) request_id: String,
}

/// 基于 SQLite 的 `usage` 存储；克隆共享同一条连接。
#[derive(Clone)]
pub(crate) struct SqliteUsageStore {
    connection: Arc<Mutex<Connection>>,
}

impl SqliteUsageStore {
    /// 打开（必要时创建目录和文件）磁盘上的库，并确保 `usage` 表就位。
    pub(crate) fn open(path: &Path) -> Result<Self, String> {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent).map_err(|error| error.to_string())?;
        }
        Self::from_connection(Connection::open(path).map_err(|error| error.to_string())?)
    }

    /// 打开内存库并建表，供测试使用。
    #[cfg(test)]
    pub(crate) fn open_in_memory() -> Result<Self, String> {
        Self::from_connection(Connection::open_in_memory().map_err(|error| error.to_string())?)
    }

    fn from_connection(connection: Connection) -> Result<Self, String> {
        connection
            .execute_batch(USAGE_SCHEMA)
            .map_err(|error| error.to_string())?;
        Ok(Self {
            connection: Arc::new(Mutex::new(connection)),
        })
    }

    fn locked(&self) -> Result<MutexGuard<'_, Connection>, String> {
        self.connection
            .lock()
            .map_err(|_| "usage connection poisoned".to_string())
    }

    /// 写入一行用量。
    pub(crate) fn insert(&self, row: &UsageRow) -> Result<(), String> {
        let input_token = token_i64(row.input_token);
        let output_token = token_i64(row.output_token);
        let cache_read = token_i64(row.cache_read);
        let cache_create = token_i64(row.cache_create);
        self.locked()?
            .execute(
                "INSERT INTO usage (
                     session_id, agent_id, provider, model,
                     input_token, output_token, cache_read, cache_create, request_id
                 )
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                params![
                    row.session_id,
                    row.agent_id,
                    row.provider,
                    row.model,
                    input_token,
                    output_token,
                    cache_read,
                    cache_create,
                    row.request_id
                ],
            )
            .map_err(|error| error.to_string())?;
        Ok(())
    }
}

fn token_i64(value: u64) -> i64 {
    i64::try_from(value).unwrap_or(i64::MAX)
}

#[cfg(test)]
#[path = "../../../tests/unit/codeagent/context/usage_store/tests.rs"]
mod tests;
