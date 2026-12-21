//! SQLite connection cache and FTS5 schema management.

use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard, OnceLock},
};

use context_management_contracts::memory::MemoryError;
use rusqlite::{Connection, OptionalExtension};

const INDEX_DB_NAME: &str = "_memory_index.sqlite";

const DDL: &str = r#"
CREATE VIRTUAL TABLE IF NOT EXISTS memory_index USING fts5(
    description,
    content,
    filename UNINDEXED,
    type UNINDEXED,
    layer UNINDEXED,
    filepath UNINDEXED,
    original_description UNINDEXED
);
CREATE VIRTUAL TABLE IF NOT EXISTS memory_vocab USING fts5vocab(memory_index, 'row');
CREATE TABLE IF NOT EXISTS memory_file_mtime (
    filename TEXT PRIMARY KEY,
  mtime_ms REAL NOT NULL
);
"#;

const REQUIRED_COLUMNS: [&str; 7] = [
    "description",
    "content",
    "filename",
    "type",
    "layer",
    "filepath",
    "original_description",
];

type ConnectionCache = HashMap<PathBuf, Arc<Mutex<Connection>>>;

fn cache() -> &'static Mutex<ConnectionCache> {
    static CACHE: OnceLock<Mutex<ConnectionCache>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

pub(crate) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

pub(crate) fn db_path(memory_dir: &Path) -> PathBuf {
    memory_dir.join(INDEX_DB_NAME)
}

pub(crate) fn connection_for(db_path: &Path) -> Result<Arc<Mutex<Connection>>, MemoryError> {
    if let Some(existing) = lock(cache()).get(db_path).cloned() {
        return Ok(existing);
    }
    let connection = Connection::open(db_path).map_err(|error| {
        MemoryError::Internal(format!("cannot open memory index database: {error}"))
    })?;
    let _ = connection.busy_timeout(std::time::Duration::from_millis(5000));
    let connection = Arc::new(Mutex::new(connection));
    let mut guard = lock(cache());
    Ok(guard
        .entry(db_path.to_path_buf())
        .or_insert_with(|| connection)
        .clone())
}

pub(crate) fn remove_connection(db_path: &Path) -> Result<(), MemoryError> {
    let removed = lock(cache()).remove(db_path);
    drop(removed);
    Ok(())
}

/// Remove the database and its SQLite sidecar files when present.
pub(crate) fn remove_database_files(db_path: &Path) -> Result<(), MemoryError> {
    remove_connection(db_path)?;
    for path in [
        db_path.to_path_buf(),
        PathBuf::from(format!("{}-wal", db_path.display())),
        PathBuf::from(format!("{}-shm", db_path.display())),
    ] {
        match fs::remove_file(path) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
    }
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SchemaStatus {
    Ready,
    Missing,
    Old,
}

fn table_exists(connection: &Connection, name: &str) -> Result<bool, MemoryError> {
    let found: Option<String> = connection
        .query_row(
            "SELECT name FROM sqlite_master WHERE type IN ('table','view') AND name = ?1",
            [name],
            |row| row.get(0),
        )
        .optional()
        .map_err(sql_error)?;
    Ok(found.is_some())
}

pub(crate) fn schema_status(connection: &Connection) -> Result<SchemaStatus, MemoryError> {
    if !table_exists(connection, "memory_index")? {
        return Ok(SchemaStatus::Missing);
    }
    let mut statement = connection
        .prepare("PRAGMA table_info(memory_index)")
        .map_err(sql_error)?;
    let columns = statement
        .query_map([], |row| row.get::<_, String>(1))
        .map_err(sql_error)?
        .filter_map(Result::ok)
        .collect::<Vec<_>>();
    if !REQUIRED_COLUMNS
        .iter()
        .all(|required| columns.iter().any(|column| column == required))
    {
        return Ok(SchemaStatus::Old);
    }
    Ok(SchemaStatus::Ready)
}

pub(crate) fn initialize_schema(connection: &Connection) -> Result<(), MemoryError> {
    connection.execute_batch(DDL).map_err(sql_error)
}

pub(crate) fn drop_schema(connection: &Connection) -> Result<(), MemoryError> {
    connection
        .execute_batch(
            "DROP TABLE IF EXISTS memory_vocab;
             DROP TABLE IF EXISTS memory_index;
             DROP TABLE IF EXISTS memory_file_mtime;",
        )
        .map_err(sql_error)
}

pub(crate) fn load_mtimes(connection: &Connection) -> Result<HashMap<String, f64>, MemoryError> {
    let mut statement = connection
        .prepare("SELECT filename, mtime_ms FROM memory_file_mtime")
        .map_err(sql_error)?;
    let rows = statement
        .query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, f64>(1)?))
        })
        .map_err(sql_error)?;
    let mut map = HashMap::new();
    for row in rows {
        let (filename, mtime) = row.map_err(sql_error)?;
        map.insert(filename, mtime);
    }
    Ok(map)
}

pub(crate) fn upsert_mtime(
    connection: &Connection,
    filename: &str,
    mtime_ms: f64,
) -> Result<(), MemoryError> {
    connection
        .execute(
            "INSERT OR REPLACE INTO memory_file_mtime (filename, mtime_ms) VALUES (?1, ?2)",
            rusqlite::params![filename, mtime_ms],
        )
        .map_err(sql_error)?;
    Ok(())
}

pub(crate) fn delete_mtime(connection: &Connection, filename: &str) -> Result<(), MemoryError> {
    connection
        .execute(
            "DELETE FROM memory_file_mtime WHERE filename = ?1",
            [filename],
        )
        .map_err(sql_error)?;
    Ok(())
}

pub(crate) fn delete_rows_by_filename(
    connection: &Connection,
    filename: &str,
) -> Result<(), MemoryError> {
    let mut statement = connection
        .prepare("SELECT rowid FROM memory_index WHERE filename = ?1")
        .map_err(sql_error)?;
    let rowids = statement
        .query_map([filename], |row| row.get::<_, i64>(0))
        .map_err(sql_error)?
        .filter_map(Result::ok)
        .collect::<Vec<_>>();
    for rowid in rowids {
        connection
            .execute("DELETE FROM memory_index WHERE rowid = ?1", [rowid])
            .map_err(sql_error)?;
    }
    Ok(())
}

pub(crate) fn insert_entry(
    connection: &Connection,
    entry: &crate::memory_index_fts5::scan::IndexFile,
) -> Result<(), MemoryError> {
    connection
        .execute(
            "INSERT INTO memory_index
             (description, content, filename, type, layer, filepath, original_description)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            rusqlite::params![
                entry.description_tokens,
                entry.content_tokens,
                entry.filename,
                entry.kind,
                entry.layer,
                entry.filepath.to_string_lossy(),
                entry.original_description,
            ],
        )
        .map_err(sql_error)?;
    upsert_mtime(connection, &entry.filename, entry.mtime_ms as f64)
}

pub(crate) fn sql_error(error: rusqlite::Error) -> MemoryError {
    MemoryError::Internal(format!("memory index sqlite error: {error}"))
}
