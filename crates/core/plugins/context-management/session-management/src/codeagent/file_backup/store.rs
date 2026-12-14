//! 文件历史的 SQLite 存储：`file_history_changes`（每文件每次编辑一行）与 `file_history_reads`
//! （每会话每文件的最近读取时刻）。
//!
//! 一张表替代旧版的 `file-history-snapshot` 转录条目：编辑事实、`changes` 逐行 diff、备份文件名与
//! 版本都在库里，文件列表 / 轮次 diff / 回退查询都从库读。连接独占一把互斥锁、按进程内单连接
//! 使用；[`FileHistoryStore`] 的克隆共享同一条连接。
//!
//! 编辑事实有两个来源（`PostToolUse` 事件与 `tool.execute.result` 事件），`(session_id,
//! tool_use_id)` 上的唯一索引保证同一工具调用只落一行。
//!
//! 错误串只保留 SQLite 自身的说明：本模块不把文件路径或文件内容写进错误，调用方按
//! `codeagent_file_backup` target 记诊断。

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};

use context_management_contracts::session::{Message, MessageExt};
use rusqlite::{Connection, OptionalExtension};

/// 变更表、读取表与两条索引（表结构见设计稿 3.1.6.5）。
pub const FILE_HISTORY_SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS file_history_changes (
    id               INTEGER PRIMARY KEY AUTOINCREMENT,
    session_id       TEXT,
    message_id       TEXT,
    uuid             TEXT,
    message_index    INTEGER,
    file_path        TEXT,
    backup_file_name TEXT,
    version          INTEGER,
    changes          TEXT,
    created_at       TEXT,
    tool_use_id      TEXT,
    created          INTEGER DEFAULT 0,
    reverted         INTEGER DEFAULT 0
);
CREATE INDEX IF NOT EXISTS idx_file_history_changes_session_message
    ON file_history_changes (session_id, message_index);
CREATE INDEX IF NOT EXISTS idx_file_history_changes_session_file
    ON file_history_changes (session_id, file_path);
CREATE TABLE IF NOT EXISTS file_history_reads (
    session_id   TEXT,
    file_path    TEXT,
    last_read_at INTEGER,
    PRIMARY KEY (session_id, file_path)
);
";

/// 去重索引：同一会话的同一工具调用只允许一行（两条事件来源共用）。
///
/// 单独建索引而不放进建表批，是因为旧库要先补 `tool_use_id` 列才能建这个索引。
pub const FILE_HISTORY_TOOL_USE_INDEX: &str = "
CREATE UNIQUE INDEX IF NOT EXISTS idx_file_history_tool_use
    ON file_history_changes (session_id, tool_use_id);
";

/// 旧库补列：`tool_use_id` 是去重索引依赖的新列；`created` 是「回退新建文件即删除」依赖的列。
const ADDED_COLUMNS: [(&str, &str); 2] =
    [("tool_use_id", "TEXT"), ("created", "INTEGER DEFAULT 0")];

/// 一行待写入的文件变更。
#[derive(Clone, Copy, Debug)]
pub struct NewChange<'a> {
    /// 会话 ID。
    pub session_id: &'a str,
    /// 编辑所挂载的消息 ID。
    pub message_id: &'a str,
    /// 消息在转录里的 UUID。
    pub uuid: &'a str,
    /// 编辑所在消息在会话视图里的下标；定位不到时为 [`MISSING_MESSAGE_INDEX`]。
    pub message_index: i64,
    /// 被编辑文件路径。
    pub file_path: &'a Path,
    /// 备份文件名（`{hash}@v{n}`）。
    pub backup_file_name: &'a str,
    /// 该文件在第几次备份（从 1 起）。
    pub version: u32,
    /// 逐行 diff 的 JSON（`{insertions, deletions, hunks}`）。
    pub changes: &'a str,
    /// 记录创建时刻（RFC 3339）。
    pub created_at: &'a str,
    /// 工具调用 ID：两条事件来源按 `(session_id, tool_use_id)` 去重。
    pub tool_use_id: &'a str,
    /// 该次编辑是否创建了文件（编辑前文件不存在）。
    pub created: bool,
}

/// 一条已落库的文件变更。
#[derive(Clone, Debug)]
pub struct StoredChange {
    /// 自增主键。
    pub id: i64,
    /// 会话 ID。
    pub session_id: String,
    /// 编辑所挂载的消息 ID。
    pub message_id: String,
    /// 消息 UUID。
    pub uuid: String,
    /// 消息在会话视图里的下标。
    pub message_index: i64,
    /// 被编辑文件路径。
    pub file_path: PathBuf,
    /// 备份文件名。
    pub backup_file_name: String,
    /// 备份版本。
    pub version: u32,
    /// 逐行 diff 的 JSON。
    pub changes: String,
    /// 记录创建时刻。
    pub created_at: String,
    /// 工具调用 ID（`Edit`/`Write` 必有值）。
    pub tool_use_id: String,
    /// 该变更是否已被回退。
    pub reverted: bool,
    /// 该变更是否创建了文件（编辑前文件不存在）。
    pub created: bool,
}

/// 一条读取记录：文件路径与最近读取时刻（epoch 毫秒）。
#[derive(Clone, Debug)]
pub struct ReadEntry {
    /// 文件路径。
    pub file_path: PathBuf,
    /// 最近读取时刻（epoch 毫秒）。
    pub last_read_at: u64,
}

/// 消息定位失败时的下标：落在任何一轮之外，不参与轮次 diff。
pub const MISSING_MESSAGE_INDEX: i64 = -1;

/// 一份文件在本次查询范围内的第一条编辑前镜像。
pub(super) struct DiffInput {
    pub file_path: PathBuf,
    pub backup_file_name: String,
    pub created: bool,
}

/// 路径的库内文本形态。
fn path_text(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

/// `usize`/`u64` → `i64` 的饱和转换（SQLite 整数列）。
fn to_i64(value: u64) -> i64 {
    i64::try_from(value).unwrap_or(i64::MAX)
}

/// 基于 SQLite 的文件历史存储；克隆共享同一条连接。
#[derive(Clone)]
pub struct FileHistoryStore {
    connection: Arc<Mutex<Connection>>,
}

impl FileHistoryStore {
    /// 打开（必要时创建）磁盘上的库，并确保 schema 就位；父目录不存在时先创建。
    pub fn open(path: &Path) -> Result<Self, String> {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)
                .map_err(|error| format!("create parent directory: {}", error.kind()))?;
        }
        Self::from_connection(Connection::open(path).map_err(|error| error.to_string())?)
    }

    /// 打开一个内存库（测试与一次性查询用），并确保 schema 就位。
    pub fn open_in_memory() -> Result<Self, String> {
        Self::from_connection(Connection::open_in_memory().map_err(|error| error.to_string())?)
    }

    fn from_connection(connection: Connection) -> Result<Self, String> {
        connection
            .execute_batch(FILE_HISTORY_SCHEMA)
            .map_err(|error| error.to_string())?;
        // 旧库要先补列，再建去重索引。
        ensure_columns(&connection)?;
        connection
            .execute_batch(FILE_HISTORY_TOOL_USE_INDEX)
            .map_err(|error| error.to_string())?;
        Ok(Self {
            connection: Arc::new(Mutex::new(connection)),
        })
    }

    fn locked(&self) -> Result<MutexGuard<'_, Connection>, String> {
        self.connection
            .lock()
            .map_err(|_| "file history connection poisoned".to_string())
    }

    /// 写入一行变更，返回自增主键（回退时据此把行标记为已回退）。
    ///
    /// `(session_id, tool_use_id)` 已存在时判重不插入并返回 `None`：`PostToolUse` 与
    /// `tool.execute.result` 两条来源可能先后到达同一次工具调用。
    pub fn insert_change(&self, change: &NewChange<'_>) -> Result<Option<i64>, String> {
        let connection = self.locked()?;
        let inserted = connection
            .execute(
                "INSERT INTO file_history_changes (
                     session_id, message_id, uuid, message_index,
                     file_path, backup_file_name, version, changes, created_at, tool_use_id,
                     created, reverted
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, 0)
                 ON CONFLICT(session_id, tool_use_id) DO NOTHING",
                rusqlite::params![
                    change.session_id,
                    change.message_id,
                    change.uuid,
                    change.message_index,
                    path_text(change.file_path),
                    change.backup_file_name,
                    i64::from(change.version),
                    change.changes,
                    change.created_at,
                    change.tool_use_id,
                    i64::from(change.created),
                ],
            )
            .map_err(|error| error.to_string())?;
        if inserted == 0 {
            return Ok(None);
        }
        Ok(Some(connection.last_insert_rowid()))
    }

    /// 该工具调用是否已经落过一行（两条事件来源的快速判重）。
    ///
    /// `tool_use_id` 为空时无法判重，一律返回 `false`。
    pub fn tool_use_recorded(&self, session_id: &str, tool_use_id: &str) -> Result<bool, String> {
        if tool_use_id.is_empty() {
            return Ok(false);
        }
        let connection = self.locked()?;
        let found: Option<i64> = connection
            .query_row(
                "SELECT id FROM file_history_changes
                  WHERE session_id = ?1 AND tool_use_id = ?2
                  LIMIT 1",
                rusqlite::params![session_id, tool_use_id],
                |row| row.get(0),
            )
            .optional()
            .map_err(|error| error.to_string())?;
        Ok(found.is_some())
    }

    /// 读取会话内 `message_index ∈ [from, to]` 的未回退变更，按消息下标升序。
    pub fn range_changes(
        &self,
        session_id: &str,
        from: i64,
        to: i64,
    ) -> Result<Vec<StoredChange>, String> {
        self.query_changes(
            "SELECT id, session_id, message_id, uuid, message_index, file_path,
                    backup_file_name, version, changes, created_at, tool_use_id, created,
                    reverted
               FROM file_history_changes
              WHERE session_id = ?1 AND message_index >= ?2 AND message_index <= ?3
                AND reverted = 0
              ORDER BY message_index ASC, id ASC",
            rusqlite::params![session_id, from, to],
        )
    }

    /// 按消息与落库顺序取每个文件第一条备份。查询不加载历史全文 changes，
    /// 并复核当前消息身份，避免对话被截断后把复用同一下标的新分支与旧变更混在一起。
    pub(super) fn diff_inputs(
        &self,
        session_id: &str,
        from: i64,
        messages: &[Message],
    ) -> Result<Vec<DiffInput>, String> {
        const MAX_FILES: usize = 512;
        const MAX_CHANGES: usize = 32_768;
        let connection = self.locked()?;
        let mut statement = connection
            .prepare(
                "SELECT message_index, message_id, file_path, backup_file_name, created
                   FROM file_history_changes
                  WHERE session_id = ?1 AND message_index >= ?2 AND message_index < ?3
                    AND reverted = 0
                  ORDER BY message_index ASC, id ASC",
            )
            .map_err(|e| e.to_string())?;
        let mut rows = statement
            .query(rusqlite::params![session_id, from, messages.len()])
            .map_err(|e| e.to_string())?;
        let mut inputs = Vec::new();
        let mut seen = std::collections::HashSet::new();
        let mut scanned = 0;
        while let Some(row) = rows.next().map_err(|e| e.to_string())? {
            scanned += 1;
            if scanned > MAX_CHANGES {
                return Err("message diff history limit exceeded".into());
            }
            let index: usize = row.get(0).map_err(|e| e.to_string())?;
            let id: String = row.get(1).map_err(|e| e.to_string())?;
            if id.is_empty() || messages[index].head().id.0 != id {
                continue;
            }
            let file_path = PathBuf::from(row.get::<_, String>(2).map_err(|e| e.to_string())?);
            if !seen.insert(file_path.clone()) {
                continue;
            }
            if inputs.len() >= MAX_FILES {
                return Err("message diff file limit exceeded".into());
            }
            inputs.push(DiffInput {
                file_path,
                backup_file_name: row.get(3).map_err(|e| e.to_string())?,
                created: row.get(4).map_err(|e| e.to_string())?,
            });
        }
        Ok(inputs)
    }

    /// 读取会话全部未回退变更，按消息下标升序。
    pub fn changes_for_session(&self, session_id: &str) -> Result<Vec<StoredChange>, String> {
        self.query_changes(
            "SELECT id, session_id, message_id, uuid, message_index, file_path,
                    backup_file_name, version, changes, created_at, tool_use_id, created,
                    reverted
               FROM file_history_changes
              WHERE session_id = ?1 AND reverted = 0
              ORDER BY message_index ASC, id ASC",
            rusqlite::params![session_id],
        )
    }

    /// 读取单条变更（含已回退行）：回退时据此取 `changes` 做 diff 统计。
    pub fn record(&self, record_id: i64) -> Result<Option<StoredChange>, String> {
        let connection = self.locked()?;
        connection
            .query_row(
                "SELECT id, session_id, message_id, uuid, message_index, file_path,
                        backup_file_name, version, changes, created_at, tool_use_id, created,
                        reverted
                   FROM file_history_changes WHERE id = ?1",
                rusqlite::params![record_id],
                read_change,
            )
            .optional()
            .map_err(|error| error.to_string())
    }

    /// 该文件已落库的最大版本号；从未记录过时返回 `None`（首次版本为 1）。
    pub fn latest_version(
        &self,
        session_id: &str,
        file_path: &Path,
    ) -> Result<Option<u32>, String> {
        let connection = self.locked()?;
        let version: Option<i64> = connection
            .query_row(
                "SELECT MAX(version) FROM file_history_changes
                  WHERE session_id = ?1 AND file_path = ?2",
                rusqlite::params![session_id, path_text(file_path)],
                |row| row.get(0),
            )
            .optional()
            .map_err(|error| error.to_string())?
            .flatten();
        Ok(version.and_then(|value| u32::try_from(value).ok()))
    }

    /// 该文件最近一条未回退记录的备份文件名；没有记录时返回 `None`。
    ///
    /// Write 工具只能从参数还原新内容，旧内容取这条记录的备份。
    pub fn latest_backup_file(
        &self,
        session_id: &str,
        file_path: &Path,
    ) -> Result<Option<String>, String> {
        let connection = self.locked()?;
        connection
            .query_row(
                "SELECT backup_file_name FROM file_history_changes
                  WHERE session_id = ?1 AND file_path = ?2 AND reverted = 0
                  ORDER BY id DESC LIMIT 1",
                rusqlite::params![session_id, path_text(file_path)],
                |row| row.get::<_, String>(0),
            )
            .optional()
            .map_err(|error| error.to_string())
    }

    /// 把一条记录标记为已回退（回退成功后调用）。
    pub fn mark_reverted(&self, record_id: i64) -> Result<(), String> {
        let connection = self.locked()?;
        connection
            .execute(
                "UPDATE file_history_changes SET reverted = 1 WHERE id = ?1",
                rusqlite::params![record_id],
            )
            .map_err(|error| error.to_string())?;
        Ok(())
    }

    /// 是否还有**未回退**记录引用同一个备份文件。
    ///
    /// 备份名是 `{内容 hash}@v{版本}`：不同文件在同一版本下内容相同就会共用同一个备份文件，所以
    /// 回退一条记录时不能无条件删备份——还有未回退记录在等它恢复。
    pub fn backup_referenced_by_live_record(
        &self,
        session_id: &str,
        backup_file_name: &str,
    ) -> Result<bool, String> {
        let connection = self.locked()?;
        let found: Option<i64> = connection
            .query_row(
                "SELECT 1 FROM file_history_changes
                  WHERE session_id = ?1 AND backup_file_name = ?2 AND reverted = 0
                  LIMIT 1",
                rusqlite::params![session_id, backup_file_name],
                |row| row.get(0),
            )
            .optional()
            .map_err(|error| error.to_string())?;
        Ok(found.is_some())
    }

    /// 会话的读取记录，按最近读取时刻降序、路径升序。
    pub fn files_for_session(&self, session_id: &str) -> Result<Vec<ReadEntry>, String> {
        let connection = self.locked()?;
        let mut statement = connection
            .prepare(
                "SELECT file_path, last_read_at FROM file_history_reads
                  WHERE session_id = ?1
                  ORDER BY last_read_at DESC, file_path ASC",
            )
            .map_err(|error| error.to_string())?;
        let rows = statement
            .query_map(rusqlite::params![session_id], |row| {
                Ok(ReadEntry {
                    file_path: PathBuf::from(row.get::<_, String>(0)?),
                    last_read_at: u64::try_from(row.get::<_, i64>(1)?).unwrap_or_default(),
                })
            })
            .map_err(|error| error.to_string())?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|error| error.to_string())
    }

    /// 刷新一个文件的最近读取时刻（同一 `(session, file)` 覆盖）。
    pub fn touch_read(
        &self,
        session_id: &str,
        file_path: &Path,
        last_read_at: u64,
    ) -> Result<(), String> {
        let connection = self.locked()?;
        connection
            .execute(
                "INSERT INTO file_history_reads (session_id, file_path, last_read_at)
                 VALUES (?1, ?2, ?3)
                 ON CONFLICT(session_id, file_path) DO UPDATE SET
                     last_read_at = excluded.last_read_at",
                rusqlite::params![session_id, path_text(file_path), to_i64(last_read_at)],
            )
            .map_err(|error| error.to_string())?;
        Ok(())
    }

    fn query_changes(
        &self,
        sql: &str,
        parameters: impl rusqlite::Params,
    ) -> Result<Vec<StoredChange>, String> {
        let connection = self.locked()?;
        let mut statement = connection.prepare(sql).map_err(|error| error.to_string())?;
        let rows = statement
            .query_map(parameters, read_change)
            .map_err(|error| error.to_string())?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|error| error.to_string())
    }
}

/// 旧库补列：`CREATE TABLE IF NOT EXISTS` 不会给已存在的表加列。
fn ensure_columns(connection: &Connection) -> Result<(), String> {
    let mut statement = connection
        .prepare("PRAGMA table_info(file_history_changes)")
        .map_err(|error| error.to_string())?;
    let existing: Vec<String> = statement
        .query_map([], |row| row.get::<_, String>(1))
        .map_err(|error| error.to_string())?
        .collect::<Result<_, _>>()
        .map_err(|error| error.to_string())?;
    for (column, declaration) in ADDED_COLUMNS {
        if existing.iter().any(|name| name == column) {
            continue;
        }
        connection
            .execute_batch(&format!(
                "ALTER TABLE file_history_changes ADD COLUMN {column} {declaration}"
            ))
            .map_err(|error| error.to_string())?;
    }
    Ok(())
}

/// 把一行查询结果读成 [`StoredChange`]。
fn read_change(row: &rusqlite::Row<'_>) -> rusqlite::Result<StoredChange> {
    Ok(StoredChange {
        id: row.get(0)?,
        session_id: row.get(1)?,
        message_id: row.get(2)?,
        uuid: row.get(3)?,
        message_index: row.get(4)?,
        file_path: PathBuf::from(row.get::<_, String>(5)?),
        backup_file_name: row.get(6)?,
        version: u32::try_from(row.get::<_, i64>(7)?).unwrap_or_default(),
        changes: row.get(8)?,
        created_at: row.get(9)?,
        tool_use_id: row.get::<_, Option<String>>(10)?.unwrap_or_default(),
        created: row.get::<_, i64>(11)? != 0,
        reverted: row.get::<_, i64>(12)? != 0,
    })
}
