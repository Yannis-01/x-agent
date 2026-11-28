//! 更新写连接的代际标记，并在已有可恢复基线后截断 WAL。

use crate::storage::BackupError;
use rusqlite::{Connection, OptionalExtension};

pub(super) fn activate(writer: &Connection, source_version: i64) -> Result<String, BackupError> {
    if data_version(writer)? != source_version {
        // 另一连接在复制基线后提交，截断会使该提交既不在基线也不在新 WAL。
        return Err(BackupError::SourceBusy);
    }
    writer.execute_batch(
        "CREATE TEMP TABLE IF NOT EXISTS codeagent_wal_generation (
             generation TEXT NOT NULL
         );",
    )?;
    let previous = current_generation(writer).optional()?;
    let old_autocheckpoint: i64 =
        writer.pragma_query_value(None, "wal_autocheckpoint", |row| row.get(0))?;
    let update = |generation, auto_checkpoint: i64| -> rusqlite::Result<()> {
        writer.execute("DELETE FROM temp.codeagent_wal_generation", [])?;
        if let Some(generation) = generation {
            writer.execute(
                "INSERT INTO temp.codeagent_wal_generation VALUES (?1)",
                [generation],
            )?;
        }
        writer.pragma_update(None, "wal_autocheckpoint", auto_checkpoint)
    };
    let next: String =
        writer.query_row("SELECT lower(hex(randomblob(16)))", [], |row| row.get(0))?;
    let result = update(Some(next.as_str()), 0)
        .map_err(BackupError::from)
        .and_then(|()| {
            if data_version(writer)? != source_version {
                return Err(BackupError::SourceBusy);
            }
            if checkpoint(writer)? == (0, 0, 0) {
                Ok(())
            } else {
                Err(BackupError::SourceBusy)
            }
        });
    if let Err(error) = result {
        // 检查点失败时保留原代标记和自动检查点配置，允许原代重试。
        update(previous.as_deref(), old_autocheckpoint)?;
        return Err(error);
    }
    match data_version(writer) {
        Ok(version) if version == source_version => Ok(next),
        // 截断已经发生，旧代仍可恢复但不能继续接收新帧。
        _ => Err(BackupError::WalSourceChanged),
    }
}

pub(super) fn data_version(writer: &Connection) -> rusqlite::Result<i64> {
    writer.query_row("PRAGMA main.data_version", [], |row| row.get(0))
}

fn checkpoint(writer: &Connection) -> rusqlite::Result<(i64, i64, i64)> {
    writer.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |row| {
        Ok((row.get(0)?, row.get(1)?, row.get(2)?))
    })
}

pub(super) fn current_generation(writer: &Connection) -> rusqlite::Result<String> {
    writer.query_row(
        "SELECT generation FROM temp.codeagent_wal_generation",
        [],
        |row| row.get(0),
    )
}
