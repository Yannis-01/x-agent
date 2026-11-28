//! SQLx 迁移历史、备份判定与审计记录。

use super::{EmbeddedMigrations, migration_error};
use crate::storage::{SqliteStore, StorageResult};
use futures_executor::block_on;
use rusqlite::{Connection, OpenFlags};
use sqlx_core::{
    migrate::{MigrateError, Migrator},
    query::query,
    query_scalar::query_scalar,
};
use sqlx_sqlite::SqliteConnection;
use std::path::Path;

impl SqliteStore {
    /// 在独立启动副本上验证现有迁移历史，判定是否需要先准备迁移备份。
    pub fn needs_startup_migration_backup(path: impl AsRef<Path>) -> StorageResult<bool> {
        // 仅打开启动私有副本，允许 SQLite 在检查历史前处理副本内的热回滚日志。
        let connection = Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NOFOLLOW,
        )?;
        let table: bool = connection.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type = 'table' AND name = '_sqlx_migrations')",
            [],
            |row| row.get(0),
        )?;
        if !table {
            return Ok(connection.query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type = 'table'
                               AND substr(name, 1, 7) <> 'sqlite_')",
                [],
                |row| row.get(0),
            )?);
        }
        let migrator = block_on(Migrator::new(EmbeddedMigrations)).map_err(migration_error)?;
        let mut statement = connection
            .prepare("SELECT version, success, checksum FROM _sqlx_migrations ORDER BY version")?;
        let mut rows = statement.query([])?;
        let mut applied = 0;
        while let Some(row) = rows.next()? {
            let version: i64 = row.get(0)?;
            let success: bool = row.get(1)?;
            let checksum: Vec<u8> = row.get(2)?;
            if !success {
                return Err(migration_error(MigrateError::Dirty(version)));
            }
            let expected = migrator
                .iter()
                .find(|migration| {
                    migration.version == version && !migration.migration_type.is_down_migration()
                })
                .ok_or_else(|| migration_error(MigrateError::VersionMissing(version)))?;
            if checksum != expected.checksum.as_ref() {
                return Err(migration_error(MigrateError::VersionMismatch(version)));
            }
            applied += 1;
        }
        Ok(applied < migration_count(&migrator))
    }
}

pub(super) fn migration_count(migrator: &Migrator) -> usize {
    migrator
        .iter()
        .filter(|migration| !migration.migration_type.is_down_migration())
        .count()
}

pub(super) async fn applied_migration_count(
    connection: &mut SqliteConnection,
) -> Result<i64, sqlx_core::Error> {
    let has_history: bool = query_scalar(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type = 'table' AND name = '_sqlx_migrations')",
    )
    .fetch_one(&mut *connection)
    .await?;
    if has_history {
        return query_scalar("SELECT count(*) FROM _sqlx_migrations WHERE success")
            .fetch_one(connection)
            .await;
    }
    Ok(0)
}

pub(super) async fn record_migration(
    connection: &mut SqliteConnection,
    migrator: &Migrator,
) -> Result<(), sqlx_core::Error> {
    use sha2::{Digest, Sha256};
    let mut digest = Sha256::new();
    for migration in migrator
        .iter()
        .filter(|entry| !entry.migration_type.is_down_migration())
    {
        digest.update(migration.version.to_be_bytes());
        digest.update(migration.checksum.as_ref());
    }
    let checksum = format!("{:x}", digest.finalize());
    let audit_id = format!("schema-migration:{checksum}");
    // 成功应用旧库升级时的维护审计与脚本版本一起写入，重复启动不会追加记录。
    query(
        "INSERT INTO audit_records(audit_id, occurred_at, trace_id, request_id, subject_id,
          action, resource, decision, details_digest, retention_until)
         VALUES (?1, strftime('%Y-%m-%dT%H:%M:%fZ','now'), ?1, ?1, 'local-user',
          'schema_migration', 'sqlite_schema', 'Applied', ?2,
          strftime('%Y-%m-%dT%H:%M:%fZ','now','+90 days'))
         ON CONFLICT(audit_id) DO NOTHING",
    )
    .bind(audit_id)
    .bind(checksum)
    .execute(connection)
    .await?;
    Ok(())
}
