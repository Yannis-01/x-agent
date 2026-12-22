//! `session_meta` 表的 SQLite projection-cache：建表与旧表迁移、按会话加载、整会话替换与删除。
//!
//! 这张表只是可重建的投影缓存：事实源是转录里的 `MetadataChanged` 事件。每行记录它投影到的
//! transcript 修订、元数据投影修订与 projection 版本；行序按 transcript 修订而不是
//! `updated_at` 判断。
//!
//! 除行数据外，每个会话还有一条独立的水位记录（`session_meta_checkpoint`）：投影为空（全部
//! 键都被删除）时行里没有修订可比较，水位必须单独持久化，否则更旧的快照会把空投影重新写成
//! 非空。行替换、水位校验与水位更新在同一个事务内完成。
//!
//! 连接独占一把互斥锁并按进程内单连接使用；`SqliteMetaStore` 的克隆共享同一条连接，
//! 因此内存库与磁盘库在多处引用时看到同一份数据。

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard};

use context_management_contracts::session::session_meta::MetaValue;
use core_contracts::SessionId;
use rusqlite::{Connection, OptionalExtension};

/// `session_meta` projection-cache 表与按会话查询的索引（设计稿 3.1.6.5）。
pub(crate) const SESSION_META_SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS session_meta (
    session_id  TEXT NOT NULL,
    plugin_name TEXT NOT NULL,
    name        TEXT NOT NULL,
    value       TEXT NOT NULL,
    transcript_revision INTEGER NOT NULL,
    metadata_projection_revision INTEGER NOT NULL,
    projection_version INTEGER NOT NULL,
    updated_at  INTEGER NOT NULL,
    PRIMARY KEY (session_id, plugin_name, name)
);
CREATE INDEX IF NOT EXISTS idx_session_meta_session ON session_meta (session_id);
CREATE TABLE IF NOT EXISTS session_meta_checkpoint (
    session_id          TEXT PRIMARY KEY,
    transcript_revision INTEGER NOT NULL,
    updated_at          INTEGER NOT NULL
);
";

/// 旧版表缺少的三列：迁移时补列并把旧行标成不可信的版本 0。
const CACHE_COLUMNS: [(&str, &str); 3] = [
    ("transcript_revision", "INTEGER NOT NULL DEFAULT 0"),
    ("metadata_projection_revision", "INTEGER NOT NULL DEFAULT 0"),
    ("projection_version", "INTEGER NOT NULL DEFAULT 0"),
];

/// 一行元数据投影。
#[derive(Clone, Debug, PartialEq)]
pub struct MetaRow {
    pub session_id: SessionId,
    pub plugin_name: String,
    pub name: String,
    pub value: MetaValue,
    /// 该值投影到的 transcript 修订。
    pub transcript_revision: u64,
    /// 元数据投影序号。
    pub metadata_projection_revision: u64,
    /// projection-cache 版本。
    pub projection_version: u32,
    pub updated_at: u64,
}

/// 元数据投影缓存端口：测试与适配器可替换实现。
pub trait MetaStore: Send + Sync {
    /// 写入一行：同一 `(session_id, plugin_name, name)` 覆盖值与修订。
    ///
    /// 行级写入**不推进**会话水位（水位只由 [`Self::replace_session`] 在同一事务里更新），
    /// 因此仅供诊断/测试或单行补偿使用；投影更新一律走整份替换。
    fn upsert(&self, row: &MetaRow) -> Result<(), String>;

    /// 读取一个会话的全部行，按 `transcript_revision` 升序、同时刻按写入顺序（`rowid`）排列。
    fn load(&self, session_id: &SessionId) -> Result<Vec<MetaRow>, String>;

    /// 用一个会话的完整投影原子替换它的全部行（事务内先删后插）：重建与增量补齐都走这里，
    /// 失败时旧行保持原样。
    ///
    /// `transcript_revision` 是这份快照声称追平的水位。写入前在**同一事务内**比较库中已存行
    /// 的最大修订：较旧的快照直接跳过并返回 `false`，所以并发（或跨进程）里较慢的那次写入
    /// 无法把更新的投影降级为旧值。只有 `true` 表示库中内容已被这份快照替换。
    fn replace_session(
        &self,
        session_id: &SessionId,
        rows: &[MetaRow],
        transcript_revision: u64,
    ) -> Result<bool, String>;

    /// 读取一个会话已持久化投影的水位；从未写过时返回 `None`。
    ///
    /// 水位独立于行保存：投影为空时行里查不到修订，仍必须能判断"这份空投影已经追平到哪"。
    fn checkpoint(&self, session_id: &SessionId) -> Result<Option<u64>, String>;

    /// 删除一项（墓碑生效后投影里不再有该键）。
    ///
    /// 与 [`Self::upsert`] 一样不推进水位：删除键的正式路径是 tombstone 事件 + 整份替换。
    fn delete_key(
        &self,
        session_id: &SessionId,
        plugin_name: &str,
        name: &str,
    ) -> Result<(), String>;

    /// 批量读取列表所需的缓存行与水位；默认逐会话回退。
    fn load_cached_batch(
        &self,
        session_ids: &[SessionId],
    ) -> Result<Vec<(SessionId, Vec<MetaRow>, Option<u64>)>, String> {
        let mut out = Vec::with_capacity(session_ids.len());
        for session_id in session_ids {
            let rows = self.load(session_id)?;
            let watermark = self.checkpoint(session_id)?;
            out.push((session_id.clone(), rows, watermark));
        }
        Ok(out)
    }

    /// 删除一个会话的全部行与水位记录（其余会话不受影响）。
    fn delete_session(&self, session_id: &SessionId) -> Result<(), String>;
}

/// 基于 SQLite 的元数据投影缓存；克隆共享同一条连接。
#[derive(Clone)]
pub struct SqliteMetaStore {
    connection: Arc<Mutex<Connection>>,
}

impl SqliteMetaStore {
    /// 打开（必要时创建）磁盘上的库，并确保 schema 与迁移就位。
    ///
    /// 父目录不存在时先创建。
    pub fn open(path: &Path) -> Result<Self, String> {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)
                .map_err(|error| format!("create {}: {error}", parent.display()))?;
        }
        Self::from_connection(Connection::open(path).map_err(|error| error.to_string())?)
    }

    /// 打开一个内存库，并确保 schema 与迁移就位。
    pub fn open_in_memory() -> Result<Self, String> {
        Self::from_connection(Connection::open_in_memory().map_err(|error| error.to_string())?)
    }

    fn from_connection(connection: Connection) -> Result<Self, String> {
        connection
            .execute_batch(SESSION_META_SCHEMA)
            .map_err(|error| error.to_string())?;
        migrate_cache_columns(&connection)?;
        Ok(Self {
            connection: Arc::new(Mutex::new(connection)),
        })
    }

    fn locked(&self) -> Result<MutexGuard<'_, Connection>, String> {
        self.connection
            .lock()
            .map_err(|_| "session_meta connection poisoned".to_string())
    }
}

/// 旧表（只有 name/value/updated_at）迁移为 projection-cache：补齐三列，旧行保留但
/// `projection_version = 0`，读取方据此认定其不可信并从事件日志重建。
fn migrate_cache_columns(connection: &Connection) -> Result<(), String> {
    let mut statement = connection
        .prepare("PRAGMA table_info(session_meta)")
        .map_err(|error| error.to_string())?;
    let existing: Vec<String> = statement
        .query_map([], |row| row.get::<_, String>(1))
        .map_err(|error| error.to_string())?
        .collect::<Result<_, _>>()
        .map_err(|error| error.to_string())?;
    for (column, declaration) in CACHE_COLUMNS {
        if existing.iter().any(|name| name == column) {
            continue;
        }
        connection
            .execute_batch(&format!(
                "ALTER TABLE session_meta ADD COLUMN {column} {declaration}"
            ))
            .map_err(|error| error.to_string())?;
    }
    Ok(())
}

fn encode_value(value: &MetaValue) -> Result<String, String> {
    serde_json::to_string(value).map_err(|error| error.to_string())
}

/// 当前时间（epoch 毫秒），只用于水位记录的 `updated_at` 诊断字段。
fn now_millis() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or_default()
}

fn insert_row(connection: &Connection, row: &MetaRow) -> Result<(), String> {
    let value = encode_value(&row.value)?;
    let transcript_revision =
        i64::try_from(row.transcript_revision).map_err(|_| "transcript_revision out of range")?;
    let metadata_projection_revision = i64::try_from(row.metadata_projection_revision)
        .map_err(|_| "metadata_projection_revision out of range")?;
    let projection_version = i64::from(row.projection_version);
    let updated_at = i64::try_from(row.updated_at).map_err(|_| "updated_at out of range")?;
    connection
        .execute(
            "INSERT INTO session_meta (
                 session_id, plugin_name, name, value,
                 transcript_revision, metadata_projection_revision, projection_version, updated_at
             )
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
             ON CONFLICT(session_id, plugin_name, name) DO UPDATE SET
                 value = excluded.value,
                 transcript_revision = excluded.transcript_revision,
                 metadata_projection_revision = excluded.metadata_projection_revision,
                 projection_version = excluded.projection_version,
                 updated_at = excluded.updated_at",
            rusqlite::params![
                row.session_id.as_str(),
                row.plugin_name,
                row.name,
                value,
                transcript_revision,
                metadata_projection_revision,
                projection_version,
                updated_at
            ],
        )
        .map_err(|error| error.to_string())?;
    Ok(())
}

impl MetaStore for SqliteMetaStore {
    fn upsert(&self, row: &MetaRow) -> Result<(), String> {
        let connection = self.locked()?;
        insert_row(&connection, row)
    }
    fn load(&self, session_id: &SessionId) -> Result<Vec<MetaRow>, String> {
        let connection = self.locked()?;
        let rows = query_rows(&connection, session_id)?;
        rows.into_iter().map(stored_row).collect()
    }

    fn load_cached_batch(
        &self,
        session_ids: &[SessionId],
    ) -> Result<Vec<(SessionId, Vec<MetaRow>, Option<u64>)>, String> {
        let connection = self.locked()?;
        let mut rows_by_session: HashMap<SessionId, Vec<MetaRow>> = HashMap::new();
        let mut watermarks: HashMap<SessionId, u64> = HashMap::new();
        for chunk in session_ids.chunks(400) {
            let placeholders = std::iter::repeat("?")
                .take(chunk.len())
                .collect::<Vec<_>>()
                .join(",");
            let sql = format!(
                "SELECT session_id, plugin_name, name, value,
                        transcript_revision, metadata_projection_revision,
                        projection_version, updated_at
                 FROM session_meta WHERE session_id IN ({placeholders})
                 ORDER BY session_id, transcript_revision ASC, rowid ASC"
            );
            let mut statement = connection
                .prepare(&sql)
                .map_err(|error| error.to_string())?;
            let rows = statement
                .query_map(
                    rusqlite::params_from_iter(chunk.iter().map(|id| id.as_str())),
                    |row| {
                        Ok((
                            row.get::<_, String>(0)?,
                            row.get::<_, String>(1)?,
                            row.get::<_, String>(2)?,
                            row.get::<_, String>(3)?,
                            row.get::<_, i64>(4)?,
                            row.get::<_, i64>(5)?,
                            row.get::<_, i64>(6)?,
                            row.get::<_, i64>(7)?,
                        ))
                    },
                )
                .map_err(|error| error.to_string())?;
            for row in rows {
                let row = stored_row(row.map_err(|error| error.to_string())?)?;
                rows_by_session
                    .entry(row.session_id.clone())
                    .or_default()
                    .push(row);
            }
            let watermark_sql = format!(
                "SELECT session_id, transcript_revision FROM session_meta_checkpoint
                 WHERE session_id IN ({placeholders})"
            );
            let mut statement = connection
                .prepare(&watermark_sql)
                .map_err(|error| error.to_string())?;
            let marks = statement
                .query_map(
                    rusqlite::params_from_iter(chunk.iter().map(|id| id.as_str())),
                    |row| Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?)),
                )
                .map_err(|error| error.to_string())?;
            for mark in marks {
                let (session_id, revision) = mark.map_err(|error| error.to_string())?;
                let revision = u64::try_from(revision)
                    .map_err(|_| "negative checkpoint transcript_revision".to_string())?;
                watermarks.insert(SessionId::from(session_id), revision);
            }
        }
        let mut out = Vec::with_capacity(session_ids.len());
        for session_id in session_ids {
            let rows = rows_by_session.remove(session_id).unwrap_or_default();
            let watermark = watermarks
                .get(session_id)
                .copied()
                .or_else(|| rows.iter().map(|row| row.transcript_revision).max());
            out.push((session_id.clone(), rows, watermark));
        }
        Ok(out)
    }

    fn replace_session(
        &self,
        session_id: &SessionId,
        rows: &[MetaRow],
        transcript_revision: u64,
    ) -> Result<bool, String> {
        let mut connection = self.locked()?;
        let transaction = connection
            .transaction()
            .map_err(|error| error.to_string())?;
        // 事务内复核水位：并发的较旧写入不能覆盖较新的行。水位以独立记录为准（空投影也能
        // 保留），旧库没有水位记录时回退到行内最大修订。
        let stored = stored_watermark(&transaction, session_id)?;
        if let Some(stored) = stored
            && stored > transcript_revision
        {
            return Ok(false);
        }
        transaction
            .execute(
                "DELETE FROM session_meta WHERE session_id = ?1",
                rusqlite::params![session_id.as_str()],
            )
            .map_err(|error| error.to_string())?;
        for row in rows {
            insert_row(&transaction, row)?;
        }
        let revision =
            i64::try_from(transcript_revision).map_err(|_| "transcript_revision out of range")?;
        let updated_at = i64::try_from(now_millis()).map_err(|_| "updated_at out of range")?;
        transaction
            .execute(
                "INSERT INTO session_meta_checkpoint (session_id, transcript_revision, updated_at)
                 VALUES (?1, ?2, ?3)
                 ON CONFLICT(session_id) DO UPDATE SET
                     transcript_revision = excluded.transcript_revision,
                     updated_at = excluded.updated_at",
                rusqlite::params![session_id.as_str(), revision, updated_at],
            )
            .map_err(|error| error.to_string())?;
        transaction.commit().map_err(|error| error.to_string())?;
        Ok(true)
    }

    fn checkpoint(&self, session_id: &SessionId) -> Result<Option<u64>, String> {
        let connection = self.locked()?;
        stored_watermark(&connection, session_id)
    }

    fn delete_key(
        &self,
        session_id: &SessionId,
        plugin_name: &str,
        name: &str,
    ) -> Result<(), String> {
        self.locked()?
            .execute(
                "DELETE FROM session_meta
                 WHERE session_id = ?1 AND plugin_name = ?2 AND name = ?3",
                rusqlite::params![session_id.as_str(), plugin_name, name],
            )
            .map_err(|error| error.to_string())?;
        Ok(())
    }

    fn delete_session(&self, session_id: &SessionId) -> Result<(), String> {
        let mut connection = self.locked()?;
        let transaction = connection
            .transaction()
            .map_err(|error| error.to_string())?;
        transaction
            .execute(
                "DELETE FROM session_meta WHERE session_id = ?1",
                rusqlite::params![session_id.as_str()],
            )
            .map_err(|error| error.to_string())?;
        transaction
            .execute(
                "DELETE FROM session_meta_checkpoint WHERE session_id = ?1",
                rusqlite::params![session_id.as_str()],
            )
            .map_err(|error| error.to_string())?;
        transaction.commit().map_err(|error| error.to_string())?;
        Ok(())
    }
}

/// 库中已存的投影水位：优先取独立水位记录；旧库没有记录时回退到行内最大修订。
fn stored_watermark(
    connection: &Connection,
    session_id: &SessionId,
) -> Result<Option<u64>, String> {
    let persisted: Option<i64> = connection
        .query_row(
            "SELECT transcript_revision FROM session_meta_checkpoint WHERE session_id = ?1",
            rusqlite::params![session_id.as_str()],
            |row| row.get(0),
        )
        .optional()
        .map_err(|error| error.to_string())?;
    if let Some(revision) = persisted {
        return u64::try_from(revision)
            .map(Some)
            .map_err(|_| "negative checkpoint transcript_revision".to_string());
    }
    let rows: Option<i64> = connection
        .query_row(
            "SELECT MAX(transcript_revision) FROM session_meta WHERE session_id = ?1",
            rusqlite::params![session_id.as_str()],
            |row| row.get(0),
        )
        .map_err(|error| error.to_string())?;
    rows.map(|revision| {
        u64::try_from(revision).map_err(|_| "negative transcript_revision".to_string())
    })
    .transpose()
}

#[cfg(test)]
#[path = "../../../tests/unit/codeagent/session_meta/store/tests.rs"]
mod tests;

/// `session_meta` 一行在 SQLite 里的原始形态。
type StoredRow = (String, String, String, String, i64, i64, i64, i64);

/// 读取某个会话的全部投影行（按修订与写入顺序）。
fn query_rows(
    connection: &rusqlite::Connection,
    session_id: &SessionId,
) -> Result<Vec<StoredRow>, String> {
    let mut statement = connection
        .prepare(
            "SELECT session_id, plugin_name, name, value,
                    transcript_revision, metadata_projection_revision,
                    projection_version, updated_at
             FROM session_meta WHERE session_id = ?1
             ORDER BY transcript_revision ASC, rowid ASC",
        )
        .map_err(|error| error.to_string())?;
    statement
        .query_map(rusqlite::params![session_id.as_str()], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, i64>(4)?,
                row.get::<_, i64>(5)?,
                row.get::<_, i64>(6)?,
                row.get::<_, i64>(7)?,
            ))
        })
        .map_err(|error| error.to_string())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|error| error.to_string())
}

/// 把原始行解析成 `MetaRow`；损坏值或负修订返回可读错误。
fn stored_row(
    (
        session_id,
        plugin_name,
        name,
        value,
        transcript_revision,
        metadata_projection_revision,
        projection_version,
        updated_at,
    ): StoredRow,
) -> Result<MetaRow, String> {
    let value = serde_json::from_str(&value)
        .map_err(|error| format!("corrupt session_meta value for {name}: {error}"))?;
    Ok(MetaRow {
        session_id: SessionId::from(session_id),
        plugin_name,
        name: name.clone(),
        value,
        transcript_revision: u64::try_from(transcript_revision)
            .map_err(|_| format!("negative transcript_revision for {name}"))?,
        metadata_projection_revision: u64::try_from(metadata_projection_revision)
            .map_err(|_| format!("negative metadata_projection_revision for {name}"))?,
        projection_version: u32::try_from(projection_version)
            .map_err(|_| format!("invalid projection_version for {name}"))?,
        updated_at: u64::try_from(updated_at)
            .map_err(|_| format!("negative updated_at for {name}"))?,
    })
}
